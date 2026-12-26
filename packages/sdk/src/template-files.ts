// Template files (decisions 7.24 part 3): mail bodies, stylesheets and text parts, report layouts and
// their asset names, partials and patches. The sandbox never reads them: the build, the trust boundary,
// reads each file from the real module folder, checks its size and encoding, and writes its text into
// the manifest, the one artifact `zn check`, the registry, the install and the upgrade gate carry. What
// the text says is `zn check`'s (zn-template, ZN-E495-ZN-E499).
//
//   reports/<name>/<name>.ts     report(...), beside <name>.html (the layout), optional <name>.test.ts
//   reports/<name>/assets/       optional images, PNG, JPEG or SVG
//   partials/<name>.html         <z-partial of="<model>" public="true">...</z-partial>
//   patches/<name>.html          <z-patch template="<id>">...</z-patch>

import { closeSync, constants, existsSync, fstatSync, lstatSync, openSync, readdirSync, readSync } from "node:fs";
import { join } from "node:path";

import { type Code, CODES, DefinitionError, SNAKE } from "./errors.ts";
import type { ManifestJson, MailJson, ReportJson, TemplateFileJson } from "./manifest.ts";
import { MAX_CSS_BYTES, MAX_REPORT_ASSETS, MAX_TEMPLATE_BYTES, MAX_TEMPLATE_FILES } from "./template-limits.ts";

/** An asset's file name: lowercase letters, digits, `_` and `-`, then `.png`, `.jpg`, `.jpeg` or `.svg` (zn-template `is_asset_name`). */
const ASSET = /^[a-z0-9][a-z0-9_-]*\.(?:png|jpe?g|svg)$/;
const REPORT_FIX = "keep one folder per report in reports/, named after it, with <name>.ts and <name>.html, an optional <name>.test.ts and an optional assets/ folder of images";

function refuse(why: string, fix: string, code: Code): never {
  throw new DefinitionError(why, fix, code);
}

function isFile(path: string): boolean {
  return lstatSync(path).isFile();
}

/** The report folders of the module folder `dir`, sorted; each checked to hold exactly its files. */
export function reportFolders(dir: string): string[] {
  const root = join(dir, "reports");
  if (!existsSync(root)) return [];
  const names: string[] = [];
  for (const name of readdirSync(root).sort()) {
    const at = join(root, name);
    if (!lstatSync(at).isDirectory()) refuse(`reports/${name} is a file`, REPORT_FIX, CODES.report);
    if (!SNAKE.test(name)) refuse(`reports/${name} is not a snake_case folder name`, REPORT_FIX, CODES.report);
    const files = readdirSync(at).sort();
    const wanted = [`${name}.html`, `${name}.ts`];
    const missing = wanted.filter((f) => !files.includes(f));
    if (missing.length > 0) refuse(`reports/${name} has no ${missing.join(", ")}`, REPORT_FIX, CODES.report);
    const extra = files.filter((f) => !wanted.includes(f) && f !== `${name}.test.ts` && f !== "assets");
    if (extra.length > 0) refuse(`reports/${name} holds ${extra.join(", ")}, which a report folder does not have`, REPORT_FIX, CODES.report);
    for (const f of [...wanted, ...files.filter((f) => f === `${name}.test.ts`)]) {
      if (!isFile(join(at, f))) refuse(`reports/${name}/${f} is not a file`, REPORT_FIX, CODES.report);
    }
    if (files.includes("assets")) reportAssets(dir, name);
    names.push(name);
  }
  return names;
}

/** The file names of `reports/<name>/assets/`, sorted: images only, at most {@link MAX_REPORT_ASSETS}. */
export function reportAssets(dir: string, name: string): string[] {
  const at = join(dir, "reports", name, "assets");
  if (!existsSync(at)) return [];
  if (!lstatSync(at).isDirectory()) refuse(`reports/${name}/assets is not a folder`, REPORT_FIX, CODES.report);
  const files = readdirSync(at).sort();
  if (files.length > MAX_REPORT_ASSETS) refuse(`reports/${name}/assets holds ${files.length} files, more than ${MAX_REPORT_ASSETS}`, "keep only the images the layout shows", CODES.report);
  for (const f of files) {
    if (!ASSET.test(f) || !isFile(join(at, f))) {
      refuse(`reports/${name}/assets/${f} is not an image file name`, "keep only .png, .jpg, .jpeg and .svg files in assets/, named in lower case letters, digits, _ and -", CODES.report);
    }
  }
  return files;
}

/** The `<name>.html` files of `partials/` or `patches/`, as names, sorted: nothing else is there, at most {@link MAX_TEMPLATE_FILES}. */
export function templateFolder(dir: string, folder: "partials" | "patches"): string[] {
  const root = join(dir, folder);
  if (!existsSync(root)) return [];
  const code = folder === "partials" ? CODES.partial : CODES.templatePatch;
  const fix = `keep only <name>.html files in ${folder}/, each named in snake_case`;
  const files = readdirSync(root).sort();
  if (files.length > MAX_TEMPLATE_FILES) refuse(`${folder}/ holds ${files.length} files, more than ${MAX_TEMPLATE_FILES}`, `keep at most ${MAX_TEMPLATE_FILES} ${folder} in one module: merge them, or move some to a module of their own`, code);
  const names: string[] = [];
  for (const file of files) {
    const name = file.endsWith(".html") ? file.slice(0, -".html".length) : "";
    if (!SNAKE.test(name)) refuse(`${folder}/${file} is not a <name>.html file with a snake_case name`, fix, code);
    if (!isFile(join(root, file))) refuse(`${folder}/${file} is not a file`, fix, code);
    names.push(name);
  }
  return names;
}

/** The text of a template file: at most `limit` bytes of UTF-8, judged on the open file before it is read, and never read past `limit + 1` bytes. */
export function templateText(dir: string, file: string, limit: number): string {
  return boundedText(dir, file, limit, CODES.templateMarkup, "split it into partials, or move repeated markup into one");
}

/** The part after the colon of a `<module>:<name>` id. */
function nameOf(id: string): string {
  return id.slice(id.indexOf(":") + 1);
}

/**
 * `manifest` with every template file's text written in: each mail's `html`, `css` and `text`, each
 * report's `layout` and `assets`, and the module's `partials` and `patches`, whatever the sandbox put in
 * their place. The mail and report ids match their folders already (`requireMailFiles`,
 * `requireReportFiles`).
 */
export function withTemplateFiles(dir: string, manifest: ManifestJson): ManifestJson {
  const module = manifest.module.name;
  const mails = (manifest.mails ?? []).map((m): MailJson => {
    const name = nameOf(m.id);
    const base = `mail/${name}/${name}`;
    const { html: _html, css: _css, text: _text, ...rest } = m;
    const text = existsSync(join(dir, `${base}.txt`)) ? templateText(dir, `${base}.txt`, MAX_TEMPLATE_BYTES) : undefined;
    return {
      ...rest,
      html: templateText(dir, `${base}.html`, MAX_TEMPLATE_BYTES),
      css: templateText(dir, `${base}.css`, MAX_CSS_BYTES),
      ...(text === undefined ? {} : { text }),
    };
  });
  const reports = (manifest.reports ?? []).map((r): ReportJson => {
    const name = nameOf(r.id);
    const { layout: _layout, assets: _assets, ...rest } = r;
    const assets = reportAssets(dir, name);
    return { ...rest, layout: templateText(dir, `reports/${name}/${name}.html`, MAX_TEMPLATE_BYTES), ...(assets.length > 0 ? { assets } : {}) };
  });
  const files = (folder: "partials" | "patches"): TemplateFileJson[] =>
    templateFolder(dir, folder).map((name) => ({ id: `${module}:${name}`, source: templateText(dir, `${folder}/${name}.html`, MAX_TEMPLATE_BYTES) }));
  const partials = files("partials");
  const patches = files("patches");
  const { mails: _mails, mailboxes, reports: _reports, partials: _partials, patches: _patches, logic, ...head } = manifest;
  return {
    ...head,
    ...(mails.length > 0 ? { mails } : {}),
    ...(mailboxes === undefined ? {} : { mailboxes }),
    ...(reports.length > 0 ? { reports } : {}),
    ...(partials.length > 0 ? { partials } : {}),
    ...(patches.length > 0 ? { patches } : {}),
    ...(logic === undefined ? {} : { logic }),
  };
}

/**
 * Every report folder of `dir` produced its definition in the template the sandbox reported, and nothing
 * else did: the ids are exactly `<module>:<folder>`. A mismatch is ZN-M036, as for mail folders.
 */
export function requireReportFiles(dir: string, module: string, reports: readonly { readonly id: string }[]): void {
  const want = reportFolders(dir).map((n) => `${module}:${n}`);
  const got = reports.map((r) => r.id).sort();
  if (JSON.stringify(want) !== JSON.stringify(got)) {
    throw new DefinitionError(
      `the sandbox reported reports ${got.join(", ") || "(none)"} for the folders ${want.join(", ") || "(none)"}`,
      "a definition changed what the build reports; remove the code that does it",
      CODES.evaluation,
    );
  }
}

/**
 * The text of a file the build reads from the real module folder (a template file, a view): a regular file
 * opened without following a link, at most `limit` bytes of UTF-8 with no byte order mark, judged on the
 * open file before it is read, and never read past `limit + 1` bytes. A refusal is `code`, with `largeFix`
 * for a file over `limit`.
 */
export function boundedText(dir: string, file: string, limit: number, code: Code, largeFix: string): string {
  let fd: number;
  try {
    fd = openSync(join(dir, file), constants.O_RDONLY | constants.O_NOFOLLOW);
  } catch {
    return refuse(`${file} could not be opened without following a link`, "keep it as a plain file in the module folder", code);
  }
  let bytes: Uint8Array;
  try {
    const stat = fstatSync(fd);
    if (!stat.isFile()) refuse(`${file} is not a regular file`, "keep it as a plain file in the module folder", code);
    if (stat.size > limit) refuse(`${file} is ${stat.size} bytes, more than ${limit}`, largeFix, code);
    // The size is the file's when it was judged; it may grow (or report 0, like a kernel file), so the
    // read stops one byte past the limit.
    const buffer = new Uint8Array(limit + 1);
    let read = 0;
    for (let n = -1; n !== 0 && read < buffer.length; read += n) n = readSync(fd, buffer, read, buffer.length - read, read);
    if (read > limit) refuse(`${file} holds more than ${limit} bytes`, largeFix, code);
    bytes = buffer.subarray(0, read);
  } finally {
    closeSync(fd);
  }
  if (bytes[0] === 0xef && bytes[1] === 0xbb && bytes[2] === 0xbf) refuse(`${file} starts with a byte order mark`, "save it as UTF-8 without a byte order mark", code);
  try {
    return new TextDecoder("utf-8", { fatal: true }).decode(bytes);
  } catch {
    return refuse(`${file} is not UTF-8`, "save it as UTF-8", code);
  }
}
