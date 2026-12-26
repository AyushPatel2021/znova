// Report definitions (decisions 7.24 part 3): one folder per report, `reports/quotation/quotation.ts`
// beside its layout `quotation.html`, an optional `quotation.test.ts` and an optional `assets/` folder of
// images. The layout is in the template language, which `zn check` reads (ZN-E495-ZN-E499); the build
// adds its text and the asset names to the manifest (`template-files.ts`).
//
//   export const Quotation = report("sales:quotation", {
//     label: "Quotation", help: "The quotation sent to the customer.",
//     model: "sales:order", roles: ["user"], records: "one",
//     language: "customer.language", filename: "Quotation {number}",
//     customize: ["manager"], ai: "never",
//   });
//
// Roles without a module are the report's own module's (`user` is `sales:user`).

import { BLANK, CODES, DefinitionError, FUNCTION_NAME, MODEL_ID } from "./errors.ts";
import { requireMailId, requirePath, roleId, subjectSlots } from "./mail.ts";
import type { ReportJson } from "./manifest.ts";
import { plainCopy, sealed } from "./snapshot.ts";
import { MAX_FILENAME_BYTES } from "./template-limits.ts";

/** Most paths `reads` may list: what one read loads (`zn check` ZN-E499). */
export const MAX_REPORT_READS = 64;

export interface ReportDef {
  readonly label: string;
  /** What the report is for, for administrators, docs and AI tools. */
  readonly help: string;
  /** The model whose records it prints. */
  readonly model: string;
  /** Any one of these roles may print it; at least one. */
  readonly roles: readonly string[];
  /** One record per document, or many records in one document. */
  readonly records: "one" | "many";
  /** Path ending in a `string` or `enum` field holding the document's language. */
  readonly language?: string;
  /** A text template with `{path}` slots for the file name; default the label and the record's display name. */
  readonly filename?: string;
  /** An exported logic function giving the layout extra values (`data.*`). */
  readonly data?: string;
  /** Field paths `data` reads; the layout's own paths are derived and need no listing. */
  readonly reads?: readonly string[];
  /** Roles that may save a tenant's override of the layout, besides account-wide administrators. */
  readonly customize?: readonly string[];
  /** `never` until an AI tool prints (rule 10). */
  readonly ai: "never";
}

/** A report's manifest entry as the definition writes it: the build adds the layout and the asset names. */
export type ReportDefJson = Omit<ReportJson, "layout" | "assets">;

export interface Report {
  readonly kind: "report";
  readonly json: ReportDefJson;
}

const KEYS = new Set(["label", "help", "model", "roles", "records", "language", "filename", "data", "reads", "customize", "ai"]);

function bad(what: string, why: string, fix?: string): never {
  throw new DefinitionError(`${what}: ${why}`, fix, CODES.report);
}

/** A list option: absent is empty. */
function listOf(what: string, key: string, value: unknown): readonly unknown[] {
  if (value === undefined) return [];
  return Array.isArray(value) ? value : bad(what, `${key} must be a list`);
}

/** A report the module prints. The file `reports/<name>/<name>.ts` exports exactly one. */
export function report(id: string, input: ReportDef): Report {
  const def = plainCopy(input, `report ${String(id)}`) as ReportDef;
  requireMailId("report", id, CODES.report);
  const what = `report ${id}`;
  const module = id.slice(0, id.indexOf(":"));
  for (const key of Object.keys(def)) if (!KEYS.has(key)) bad(what, `unknown option ${JSON.stringify(key)}`, `use only ${[...KEYS].join(", ")}`);
  for (const key of ["label", "help"] as const) {
    if (typeof def[key] !== "string" || BLANK.test(def[key])) bad(what, `${key} must be a non-empty string`, key === "help" ? "say what the report is for" : undefined);
  }
  if (typeof def.model !== "string" || !MODEL_ID.test(def.model)) bad(what, `model ${JSON.stringify(def.model)} is not a model id`, 'write it as "<module>:<entity>"');
  if (def.records !== "one" && def.records !== "many") bad(what, `records ${JSON.stringify(def.records)}`, 'use "one" or "many"');
  if (def.ai !== "never") bad(what, `ai ${JSON.stringify(def.ai)}`, 'use ai "never": no AI tool prints yet (rule 10)');
  const roleList = listOf(what, "roles", def.roles);
  if (roleList.length === 0) bad(what, "roles must list the roles that may print it");
  const roles = roleList.map((r, i) => roleId(module, r, `${what}: role ${i}`, CODES.report));
  const customize = listOf(what, "customize", def.customize).map((r, i) => roleId(module, r, `${what}: customize role ${i}`, CODES.report));
  const language = def.language === undefined ? undefined : requirePath(`${what}: language`, def.language, CODES.report);
  if (def.filename !== undefined) {
    if (typeof def.filename !== "string" || def.filename.trim() === "") bad(what, "filename must be a non-empty string", 'write a text with {path} slots, e.g. "Quotation {number}"');
    const bytes = utf8Bytes(def.filename);
    if (bytes > MAX_FILENAME_BYTES) bad(what, `filename is ${bytes} bytes long, more than ${MAX_FILENAME_BYTES}`, "name the file in a few words");
    try {
      subjectSlots(def.filename);
    } catch (error) {
      bad(what, error instanceof Error ? error.message.replace("subject", "file name") : String(error), 'write record values as {path} slots, e.g. "Quotation {number}"; no other braces');
    }
  }
  if (def.data !== undefined && (typeof def.data !== "string" || !FUNCTION_NAME.test(def.data))) bad(what, `data ${JSON.stringify(def.data)} is not a function name`, "name an exported function of a model or lib file");
  const reads = listOf(what, "reads", def.reads).map((p, i) => requirePath(`${what}: reads/${i}`, p, CODES.report));
  if (reads.length > MAX_REPORT_READS) bad(what, `reads lists ${reads.length} paths, over the ${MAX_REPORT_READS} one read may load`);
  const twice = reads.find((p, i) => reads.indexOf(p) !== i);
  if (twice !== undefined) bad(what, `reads lists ${twice} twice`);
  if (reads.length > 0 && def.data === undefined) bad(what, "reads without a data function", "reads names what data needs; the layout's own paths need no listing: remove reads, or add data");
  return sealed(
    {
      kind: "report",
      json: {
        id,
        label: def.label,
        help: def.help,
        model: def.model,
        roles,
        records: def.records,
        ...(language === undefined ? {} : { language }),
        ...(def.filename === undefined ? {} : { filename: def.filename }),
        ...(def.data === undefined ? {} : { data: def.data }),
        ...(reads.length > 0 ? { reads } : {}),
        ...(customize.length > 0 ? { customize } : {}),
        ai: def.ai,
      },
    },
    what,
  );
}

/** Bytes of `text` in UTF-8. */
function utf8Bytes(text: string): number {
  let n = 0;
  for (const ch of text) {
    const cp = ch.codePointAt(0) ?? 0;
    n += cp < 0x80 ? 1 : cp < 0x800 ? 2 : cp < 0x10000 ? 3 : 4;
  }
  return n;
}
