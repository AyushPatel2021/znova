// Mail definitions (decisions 4 "Mail definitions"): one folder per mail, three files, structure, logic
// and styles apart (CLAUDE.md rule 3): `mail/quote_sent/quote_sent.ts`, `quote_sent.html`, `quote_sent.css`,
// and an optional hand-written text part `quote_sent.txt`. The body, the text part and the subject are in
// the template language (decisions 7.24), which `zn check` reads (ZN-E495-ZN-E499); the build adds the
// files' texts to the manifest (`template-files.ts`).
//
//   export const QuoteSent = mail("sales:quote_sent", {
//     label: "Quote sent", help: "Sends the quote to the customer.",
//     model: "sales:order", records: "one", stream: "transactional",
//     to: "customer.email", language: "customer.language", company: "company", from: "user",
//     replies: true, roles: ["user"], extra: ["manager"],
//     subject: "Quote {number}", customize: ["manager"],
//     expires: "48h", timeline: true, ai: "confirm",
//   });
//
// An action sends it with `ctx.after.mail("sales:quote_sent", order)` and lists it in its `sends`; the
// send is a write-set op applied in the action's transaction and composed after commit as the caller.
// Paths are checked by `zn check` (ZN-E300, the subject's ZN-E496); the combinations here and again there
// (ZN-E301).
// Roles without a module are the mail's own module's (`user` is `sales:user`).

import { BLANK, CODES, DefinitionError, FUNCTION_NAME, MODEL_ID, SNAKE } from "./errors.ts";
import type { AiMode, MailFromJson, MailJson, MailStream } from "./manifest.ts";
import { plainCopy, sealed } from "./snapshot.ts";
import { MAX_SUBJECT_CHARS } from "./template-limits.ts";

/** Longest name part of a mail or mailbox id (`zn check` ZN-E301). */
export const MAX_MAIL_NAME = 64;
/** Most recipient paths one definition's `to` may name. */
export const MAX_MAIL_TO = 10;
/** Longest `expires`, in seconds: 72 hours (`zn check` ZN-E302). */
export const MAX_MAIL_EXPIRES_S = 72 * 3600;

export interface MailDef {
  readonly label: string;
  /** What the mail is for, for administrators, docs and AI tools. */
  readonly help: string;
  /** The model whose records the mail is about. */
  readonly model: string;
  /** `one` record per send (transactional) or `many` (a campaign). */
  readonly records: "one" | "many";
  readonly stream: MailStream;
  /** Path (or paths, at most 10) from the model ending in an `email` field: the recipients. */
  readonly to: string | readonly string[];
  /** Path ending in a `string` or `enum` field holding the recipient's language code. */
  readonly language?: string;
  /** Path ending in a `ref` to the company whose brand and sender the mail uses; default the caller's current company. */
  readonly company?: string;
  /** The company's address (the default), the caller's, or an `email` field of the record. */
  readonly from?: MailFromJson;
  /** A reply token in Reply-To: `true` posts every reply, `"recipients"` only the recipients'. */
  readonly replies?: boolean | "recipients";
  /** Any one of these roles may send it. */
  readonly roles: readonly string[];
  /** Roles that may also add addresses of their own (transactional mail only). */
  readonly extra?: readonly string[];
  /** A text template with `{path}` slots: `"Quote {number}"`. Its paths need no listing in `reads`. */
  readonly subject: string;
  /** Field paths `data` reads; the body's and the subject's own paths are derived and need no listing. */
  readonly reads?: readonly string[];
  /** An exported logic function giving the template extra values per record. */
  readonly data?: string;
  /** Campaign mail only: the subscription list whose unsubscribes it honours. */
  readonly list?: string;
  /** Give up an undelivered message after this long: `"30m"`, `"48h"`, `"3d"`; at most 72 hours. */
  readonly expires?: string;
  /** Post the sent message on the record's timeline. */
  readonly timeline?: boolean;
  /** What AI may do with a send: `confirm` (dry run, the user confirms) or `never`. */
  readonly ai: AiMode;
  /** Roles that may save a tenant's override of the mail, besides account-wide administrators. */
  readonly customize?: readonly string[];
}

/** A mail's manifest entry as the definition writes it: the build adds the files' texts. */
export type MailDefJson = Omit<MailJson, "html" | "css" | "text">;

export interface Mail {
  readonly kind: "mail";
  readonly json: MailDefJson;
}

const KEYS = new Set(["label", "help", "model", "records", "stream", "to", "language", "company", "from", "replies", "roles", "extra", "subject", "reads", "data", "list", "expires", "timeline", "ai", "customize"]);
const PATH = /^[a-z][a-z0-9]*(?:_[a-z0-9]+)*(?:\.[a-z][a-z0-9]*(?:_[a-z0-9]+)*)*$/;
const DURATION = /^([1-9][0-9]{0,5})([mhd])$/;
const UNIT: Readonly<Record<string, number>> = { m: 60, h: 3600, d: 86400 };

function bad(what: string, why: string, fix?: string): never {
  throw new DefinitionError(`${what}: ${why}`, fix, CODES.mail);
}

/** A field path as definitions name it: dotted `snake_case`. */
export function requirePath(what: string, path: unknown, code: (typeof CODES)[keyof typeof CODES] = CODES.mail): string {
  if (typeof path !== "string" || !PATH.test(path)) {
    throw new DefinitionError(`${what} ${JSON.stringify(path)} is not a field path`, 'write it as dotted snake_case field names, e.g. "customer.email"', code);
  }
  return path;
}

/** `<module>:<name>` with a `snake_case` name of at most {@link MAX_MAIL_NAME} characters. */
export function requireMailId(what: string, id: unknown, code: (typeof CODES)[keyof typeof CODES]): string {
  if (typeof id !== "string" || !MODEL_ID.test(id) || id.includes("__")) {
    throw new DefinitionError(`${what} id ${JSON.stringify(id)} is not <module>:<name>`, 'name it after its module, e.g. "sales:quote_sent"', code);
  }
  const name = id.slice(id.indexOf(":") + 1);
  if (name.length > MAX_MAIL_NAME) throw new DefinitionError(`${what} name ${JSON.stringify(name)} is ${name.length} characters long, more than ${MAX_MAIL_NAME}`, "choose a name of a few words", code);
  return id;
}

/** A role id, a bare role name taken as `module`'s own. */
export function roleId(module: string, role: unknown, what: string, code: (typeof CODES)[keyof typeof CODES]): string {
  const id = typeof role === "string" && !role.includes(":") ? `${module}:${role}` : role;
  if (typeof id !== "string" || !MODEL_ID.test(id)) throw new DefinitionError(`${what} ${JSON.stringify(role)} is not a role`, 'name a role of roles.ts ("user") or another module\'s ("contacts:user")', code);
  return id;
}

/**
 * The `{path}` slots of a subject or a file name, in order. A brace that does not open or close a slot,
 * or a slot that is not a field path, is refused: the same grammar `zn check` reads (ZN-E496).
 */
export function subjectSlots(subject: string): string[] {
  const out: string[] = [];
  let rest = subject;
  for (;;) {
    const open = rest.search(/[{}]/);
    if (open < 0) return out;
    if (rest.charAt(open) === "}") throw new Error(`the subject ${JSON.stringify(subject)} has a "}" that closes no slot`);
    const after = rest.slice(open + 1);
    const close = after.search(/[{}]/);
    if (close < 0 || after.charAt(close) !== "}") throw new Error(`the subject ${JSON.stringify(subject)} has a "{" that starts no slot`);
    const slot = after.slice(0, close);
    if (!PATH.test(slot)) throw new Error(`{${slot}} in the subject is not a field path`);
    out.push(slot);
    rest = after.slice(close + 1);
  }
}

/** Seconds of a duration `"<n>m"`, `"<n>h"` or `"<n>d"`. */
export function durationSeconds(text: string): number | undefined {
  const match = DURATION.exec(text);
  return match === null ? undefined : Number(match[1]) * (UNIT[match[2] ?? ""] ?? 0);
}

/** A mail the module sends. The file `mail/<name>/<name>.ts` exports exactly one. */
export function mail(id: string, input: MailDef): Mail {
  const def = plainCopy(input, `mail ${String(id)}`) as MailDef;
  requireMailId("mail", id, CODES.mail);
  const what = `mail ${id}`;
  const module = id.slice(0, id.indexOf(":"));
  for (const key of Object.keys(def)) if (!KEYS.has(key)) bad(what, `unknown option ${JSON.stringify(key)}`, `use only ${[...KEYS].join(", ")}`);
  for (const key of ["label", "help", "subject"] as const) {
    if (typeof def[key] !== "string" || BLANK.test(def[key])) bad(what, `${key} must be a non-empty string`, key === "help" ? "say what the mail is for" : undefined);
  }
  if (typeof def.model !== "string" || !MODEL_ID.test(def.model)) bad(what, `model ${JSON.stringify(def.model)} is not a model id`, 'write it as "<module>:<entity>"');
  if (def.records !== "one" && def.records !== "many") bad(what, `records ${JSON.stringify(def.records)}`, 'use "one" or "many"');
  if (def.stream !== "transactional" && def.stream !== "campaign") bad(what, `stream ${JSON.stringify(def.stream)}`, 'use "transactional" or "campaign"');
  const campaign = def.stream === "campaign";
  if (campaign !== (def.records === "many")) bad(what, `${def.stream} mail on ${def.records} records`, 'transactional mail is about one record, campaign mail about many: records "one" with "transactional", "many" with "campaign"');
  if (def.ai !== "confirm" && def.ai !== "never") {
    bad(what, `ai ${JSON.stringify(def.ai)}`, def.ai === "auto" ? 'a send reaches people outside the tenant: use ai "confirm" or "never"' : 'every mail declares ai: "confirm" or "never"');
  }
  if (campaign && def.ai !== "never") bad(what, "campaign mail lets AI propose sending it", 'campaigns are sent by people only: use ai "never"');
  const to = typeof def.to === "string" ? [def.to] : Array.isArray(def.to) ? [...def.to] : bad(what, "to must be a path or a list of paths");
  if (to.length === 0 || to.length > MAX_MAIL_TO) bad(what, `to names ${to.length} paths`, `name 1 to ${MAX_MAIL_TO} paths ending in an email field`);
  to.forEach((p, i) => requirePath(`${what}: to/${i}`, p));
  const language = def.language === undefined ? undefined : requirePath(`${what}: language`, def.language);
  const company = def.company === undefined ? undefined : requirePath(`${what}: company`, def.company);
  let from: MailFromJson | undefined;
  if (def.from === undefined || def.from === "company") from = undefined;
  else if (def.from === "user") from = "user";
  else if (typeof def.from === "object" && def.from !== null && Object.keys(def.from).length === 1) from = { path: requirePath(`${what}: from.path`, def.from.path) };
  else bad(what, `from ${JSON.stringify(def.from)}`, 'use "company", "user" or { path: "<email field path>" }');
  let replies: "anyone" | "recipients" | undefined;
  if (def.replies === undefined || def.replies === false) replies = undefined;
  else if (def.replies === true) replies = "anyone";
  else if (def.replies === "recipients") replies = "recipients";
  else bad(what, `replies ${JSON.stringify(def.replies)}`, 'use true, false or "recipients"');
  if (!Array.isArray(def.roles) || def.roles.length === 0) bad(what, "roles must list the roles that may send it");
  const roles = def.roles.map((r, i) => roleId(module, r, `${what}: role ${i}`, CODES.mail));
  const extra = (def.extra === undefined ? [] : Array.isArray(def.extra) ? def.extra : bad(what, "extra must be a list of roles")).map((r, i) => roleId(module, r, `${what}: extra role ${i}`, CODES.mail));
  if (campaign && extra.length > 0) bad(what, "campaign mail lets roles add addresses", "remove extra: campaign recipients come from the records only");
  const reads = (def.reads === undefined ? [] : Array.isArray(def.reads) ? def.reads : bad(what, "reads must be a list of paths")).map((p, i) => requirePath(`${what}: reads/${i}`, p));
  const twice = reads.find((p, i) => reads.indexOf(p) !== i);
  if (twice !== undefined) bad(what, `reads lists ${twice} twice`);
  const chars = codePoints(def.subject);
  if (chars > MAX_SUBJECT_CHARS) bad(what, `the subject is ${chars} characters long, more than ${MAX_SUBJECT_CHARS}`, "say what the mail is about in a short line");
  try {
    subjectSlots(def.subject);
  } catch (error) {
    return bad(what, error instanceof Error ? error.message : String(error), 'write record values as {path} slots, e.g. "Quote {number}"; no other braces');
  }
  const customize = (def.customize === undefined ? [] : Array.isArray(def.customize) ? def.customize : bad(what, "customize must be a list of roles")).map((r, i) => roleId(module, r, `${what}: customize role ${i}`, CODES.mail));
  if (def.data !== undefined && (typeof def.data !== "string" || !FUNCTION_NAME.test(def.data))) bad(what, `data ${JSON.stringify(def.data)} is not a function name`, "name an exported function of a model or lib file");
  if (def.list !== undefined) {
    if (!campaign) bad(what, "transactional mail names a subscription list", "remove list: only campaign mail honours list unsubscribes");
    if (typeof def.list !== "string" || !SNAKE.test(def.list)) bad(what, `list ${JSON.stringify(def.list)} is not snake_case`);
  }
  let expires: number | undefined;
  if (def.expires !== undefined) {
    expires = typeof def.expires === "string" ? durationSeconds(def.expires) : undefined;
    if (expires === undefined || expires > MAX_MAIL_EXPIRES_S) bad(what, `expires ${JSON.stringify(def.expires)}`, 'give up after at most 72 hours: "30m", "48h" or "3d"');
  }
  if (def.timeline !== undefined && typeof def.timeline !== "boolean") bad(what, "timeline must be true or false");
  return sealed(
    {
      kind: "mail",
      json: {
        id,
        label: def.label,
        help: def.help,
        model: def.model,
        records: def.records,
        stream: def.stream,
        to,
        ...(language === undefined ? {} : { language }),
        ...(company === undefined ? {} : { company }),
        ...(from === undefined ? {} : { from }),
        ...(replies === undefined ? {} : { replies }),
        roles,
        ...(extra.length > 0 ? { extra } : {}),
        subject: def.subject,
        ...(reads.length > 0 ? { reads } : {}),
        ...(def.data === undefined ? {} : { data: def.data }),
        ...(def.list === undefined ? {} : { list: def.list }),
        ...(expires === undefined ? {} : { expires_s: expires }),
        ...(def.timeline === true ? { timeline: true as const } : {}),
        ai: def.ai,
        ...(customize.length > 0 ? { customize } : {}),
      },
    },
    what,
  );
}

/** Characters of `text` as zn-template counts them: Unicode code points. */
function codePoints(text: string): number {
  let n = 0;
  for (const _ of text) n += 1;
  return n;
}
