// Mail definitions (decisions 4 "Mail definitions"): `mail(...)` and `mailbox(...)` write the manifest
// entries and refuse what `zn check` would, the `mail/` folder holds one folder of three files per mail,
// a build carries mails, mailboxes, action `sends` and timeline roles into the manifest, and
// `ctx.after.mail` records the `send_mail` op with the same limits zn-runtime applies.

import assert from "node:assert/strict";
import { readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";

import { SchemaSet } from "../src/json-schema.ts";
import { mail, mailbox } from "../src/index.ts";
import { durationSeconds, MAX_MAIL_EXPIRES_S, MAX_MAIL_NAME, MAX_MAIL_TO, type MailDef, subjectSlots } from "../src/mail.ts";
import { mailFolders } from "../src/mail-files.ts";
import type { MailboxDef } from "../src/mailbox.ts";
import type { Batch, Params } from "../src/logic-types.ts";
import * as records from "../src/records.ts";
import { MAX_SUBJECT_CHARS } from "../src/template-limits.ts";
import { build, MODULE_TS, REPO, SPEC, withScratch, writeModule } from "./helpers.ts";

const QUOTE: MailDef = {
  label: "Quote sent",
  help: "Sends the quote to the customer",
  model: "sales:order",
  records: "one",
  stream: "transactional",
  to: "customer.email",
  roles: ["user"],
  subject: "Quote {number}",
  reads: ["number"],
  ai: "confirm",
};

const OFFER: MailDef = {
  label: "Season offer",
  help: "Tells customers about the season",
  model: "sales:order",
  records: "many",
  stream: "campaign",
  to: "customer.email",
  roles: ["manager"],
  subject: "Our offer",
  list: "offers",
  ai: "never",
};

const INBOX: MailboxDef = {
  label: "Orders in",
  help: "Turns mail into draft orders",
  model: "sales:order",
  role: "user",
  create: "orderFromMail",
  writes: ["terms", "number", "terms"],
};

// ── mail(...) ──

test("mail() writes the manifest entry, role names as ids and defaults left out", () => {
  assert.deepEqual(mail("sales:quote_sent", QUOTE).json, {
    id: "sales:quote_sent",
    label: "Quote sent",
    help: "Sends the quote to the customer",
    model: "sales:order",
    records: "one",
    stream: "transactional",
    to: ["customer.email"],
    roles: ["sales:user"],
    subject: "Quote {number}",
    reads: ["number"],
    ai: "confirm",
  });
  const full = mail("sales:quote_sent", {
    ...QUOTE,
    to: ["customer.email", "customer.parent.email"],
    language: "customer.language",
    company: "company",
    from: { path: "salesperson.email" },
    replies: true,
    extra: ["manager", "contacts:manager"],
    subject: "Quote {number} for {customer.name}",
    reads: ["number", "customer.name"],
    data: "quoteData",
    expires: "48h",
    timeline: true,
  }).json;
  assert.deepEqual(full, {
    id: "sales:quote_sent",
    label: "Quote sent",
    help: "Sends the quote to the customer",
    model: "sales:order",
    records: "one",
    stream: "transactional",
    to: ["customer.email", "customer.parent.email"],
    language: "customer.language",
    company: "company",
    from: { path: "salesperson.email" },
    replies: "anyone",
    roles: ["sales:user"],
    extra: ["sales:manager", "contacts:manager"],
    subject: "Quote {number} for {customer.name}",
    reads: ["number", "customer.name"],
    data: "quoteData",
    expires_s: 172_800,
    timeline: true,
    ai: "confirm",
  });
  assert.equal(mail("sales:quote_sent", { ...QUOTE, from: "user", replies: "recipients" }).json.from, "user");
  assert.equal(mail("sales:quote_sent", { ...QUOTE, from: "company", replies: false }).json.from, undefined, "the default sender is left out");
  assert.deepEqual(mail("sales:season_offer", OFFER).json.list, "offers");
  assert.ok(Object.isFrozen(mail("sales:quote_sent", QUOTE).json), "a definition is fixed when it is made");
});

test("mail() refuses what zn check refuses, with ZN-M105", () => {
  const cases: readonly [string, Partial<Record<keyof MailDef | "tracking", unknown>>, RegExp, string?][] = [
    ["unknown option", { tracking: true }, /unknown option "tracking"/],
    ["blank help", { help: " " }, /help must be a non-empty string/],
    ["White_Space help", { help: "\u0085" }, /help must be a non-empty string/],
    ["blank subject", { subject: "" }, /subject must be a non-empty string/],
    ["model", { model: "order" }, /model "order" is not a model id/],
    ["records", { records: "all" }, /records "all"/],
    ["stream", { stream: "bulk" }, /stream "bulk"/],
    ["one campaign", { stream: "campaign", ai: "never" }, /campaign mail on one records/],
    ["many transactional", { records: "many" }, /transactional mail on many records/],
    ["ai auto", { ai: "auto" }, /ai "auto"\n {2}fix: a send reaches people outside the tenant/],
    ["ai missing", { ai: undefined }, /ai undefined/],
    ["no recipient", { to: [] }, /to names 0 paths/],
    ["too many recipients", { to: Array.from({ length: MAX_MAIL_TO + 1 }, () => "customer.email") }, /to names 11 paths/],
    ["to not a path", { to: "Customer.Email" }, /to\/0 "Customer\.Email" is not a field path/],
    ["to not a list", { to: 3 }, /to must be a path or a list of paths/],
    ["language", { language: "customer..language" }, /language "customer\.\.language" is not a field path/],
    ["from", { from: "admin" }, /from "admin"/],
    ["from with two keys", { from: { path: "a.email", name: "x" } }, /from \{"path":"a\.email","name":"x"\}/],
    ["replies", { replies: "all" }, /replies "all"/],
    ["no roles", { roles: [] }, /roles must list the roles that may send it/],
    ["bad role", { roles: ["Sales User"] }, /role 0 "Sales User" is not a role/],
    ["reads twice", { reads: ["number", "number"] }, /reads lists number twice/],
    ["long subject", { subject: "Q".repeat(MAX_SUBJECT_CHARS + 1) }, /the subject is 251 characters long, more than 250/],
    ["customize not a list", { customize: "manager" }, /customize must be a list of roles/],
    ["customize role", { customize: ["Sales Manager"] }, /customize role 0 "Sales Manager" is not a role/],
    ["open brace", { subject: "Quote {number" }, /has a "\{" that starts no slot/],
    ["close brace", { subject: "Quote number}" }, /has a "\}" that closes no slot/],
    ["slot not a path", { subject: "Quote {Number}" }, /\{Number\} in the subject is not a field path/],
    ["data", { data: "quote-data" }, /data "quote-data" is not a function name/],
    ["list on transactional", { list: "offers" }, /transactional mail names a subscription list/],
    ["expires too long", { expires: "73h" }, /expires "73h"/],
    ["expires in days", { expires: "4d" }, /expires "4d"/],
    ["expires zero", { expires: "0m" }, /expires "0m"/],
    ["expires unit", { expires: "48 h" }, /expires "48 h"/],
    ["timeline", { timeline: "yes" }, /timeline must be true or false/],
  ];
  for (const [name, change, message] of cases) {
    assert.throws(() => mail("sales:quote_sent", { ...QUOTE, ...change } as MailDef), (e: unknown) => e instanceof Error && e.message.startsWith("ZN-M105: mail sales:quote_sent: ") && message.test(e.message), name);
  }
  const campaign: readonly [string, Partial<MailDef>, RegExp][] = [
    ["campaign confirm", { ai: "confirm" }, /campaign mail lets AI propose sending it/],
    ["campaign extra", { extra: ["user"] }, /campaign mail lets roles add addresses/],
    ["list name", { list: "Offers" }, /list "Offers" is not snake_case/],
  ];
  for (const [name, change, message] of campaign) assert.throws(() => mail("sales:season_offer", { ...OFFER, ...change }), message, name);
  assert.throws(() => mail("quote_sent", QUOTE), /ZN-M105: mail id "quote_sent" is not <module>:<name>/);
  assert.throws(() => mail("sales:Quote", QUOTE), /ZN-M105: mail id "sales:Quote"/);
  assert.throws(() => mail("sales:quote__sent", QUOTE), /ZN-M105: mail id "sales:quote__sent"/);
  const longest = `q${"_x".repeat((MAX_MAIL_NAME - 2) / 2)}x`;
  assert.equal(longest.length, MAX_MAIL_NAME);
  assert.equal(mail(`sales:${longest}`, QUOTE).json.id, `sales:${longest}`);
  const paths = (n: number): string[] => Array.from({ length: n }, (_, i) => `f${i}`);
  assert.equal(mail("sales:quote_sent", { ...QUOTE, to: Array.from({ length: MAX_MAIL_TO }, () => "customer.email") }).json.to?.length, MAX_MAIL_TO, "ten recipient paths pass");
  assert.equal(mail("sales:quote_sent", { ...QUOTE, reads: ["number", "customer.name", ...paths(62)] }).json.reads?.length, 64, "64 read paths pass");
  assert.throws(() => mail(`sales:${longest}x`, QUOTE), /ZN-M105: mail name "q.*" is 65 characters long, more than 64/);
  // The subject is a text template: its slots need no listing in reads (decisions 7.24 part 3).
  const { reads: _reads, ...unread } = QUOTE;
  assert.equal(mail("sales:quote_sent", { ...unread, subject: "Quote {customer.name}" }).json.reads, undefined);
  assert.equal(mail("sales:quote_sent", { ...QUOTE, subject: "Q".repeat(MAX_SUBJECT_CHARS) }).json.subject.length, MAX_SUBJECT_CHARS);
  assert.deepEqual(mail("sales:quote_sent", { ...QUOTE, customize: ["manager", "contacts:manager"] }).json.customize, ["sales:manager", "contacts:manager"]);
});

test("expiry durations read minutes, hours and days, up to 72 hours", () => {
  assert.equal(durationSeconds("30m"), 1800);
  assert.equal(durationSeconds("48h"), 172_800);
  assert.equal(durationSeconds("3d"), MAX_MAIL_EXPIRES_S);
  for (const text of ["", "0h", "01h", "1w", "1.5h", "h", "1H", "1234567m"]) assert.equal(durationSeconds(text), undefined, text);
  assert.equal(mail("sales:quote_sent", { ...QUOTE, expires: "72h" }).json.expires_s, MAX_MAIL_EXPIRES_S);
  assert.equal(mail("sales:quote_sent", { ...QUOTE, expires: "4320m" }).json.expires_s, MAX_MAIL_EXPIRES_S);
  assert.throws(() => mail("sales:quote_sent", { ...QUOTE, expires: "4321m" }), /ZN-M105/);
});

test("subject slots follow the grammar zn check reads", () => {
  assert.deepEqual(subjectSlots("No slots"), []);
  assert.deepEqual(subjectSlots("{number}"), ["number"]);
  assert.deepEqual(subjectSlots("Quote {number} for {customer.name}, {customer.parent.name}"), ["number", "customer.name", "customer.parent.name"]);
  for (const bad of ["{", "}", "{}", "{ number}", "{number", "number}", "{a{b}}", "{a}}", "{customer.}", "{.name}", "{line_1x.Name}"]) {
    assert.throws(() => subjectSlots(bad), /subject/, bad);
  }
});

// ── mailbox(...) ──

test("mailbox() writes the manifest entry, writes sorted once and defaults left out", () => {
  assert.deepEqual(mailbox("sales:orders_in", INBOX).json, {
    id: "sales:orders_in",
    label: "Orders in",
    help: "Turns mail into draft orders",
    model: "sales:order",
    role: "sales:user",
    create: "orderFromMail",
    writes: ["number", "terms"],
  });
  const full = mailbox("sales:orders_in", { ...INBOX, role: "contacts:user", accept: "aligned", reply: "orderReply", acknowledge: "sales:quote_sent" }).json;
  assert.deepEqual([full.role, full.accept, full.reply, full.acknowledge], ["contacts:user", "aligned", "orderReply", "sales:quote_sent"]);
  assert.equal(mailbox("sales:orders_in", { ...INBOX, accept: "anyone" }).json.accept, undefined);
});

test("mailbox() refuses malformed definitions, with ZN-M107", () => {
  const cases: readonly [Partial<Record<keyof MailboxDef | "send", unknown>>, RegExp][] = [
    [{ send: "x" }, /unknown option "send"/],
    [{ label: "" }, /label must be a non-empty string/],
    [{ model: "order" }, /model "order" is not a model id/],
    [{ role: "Intake Team" }, /role "Intake Team" is not a role/],
    [{ accept: "everyone" }, /accept "everyone"/],
    [{ create: undefined }, /create undefined is not a function name/],
    [{ reply: "order reply" }, /reply "order reply" is not a function name/],
    [{ acknowledge: "received" }, /acknowledge "received" is not a mail id/],
    [{ writes: [] }, /writes must list the fields its functions set/],
    [{ writes: ["Title"] }, /writes names "Title", which is not a field name/],
  ];
  for (const [change, message] of cases) {
    assert.throws(() => mailbox("sales:orders_in", { ...INBOX, ...change } as MailboxDef), (e: unknown) => e instanceof Error && e.message.startsWith("ZN-M107: mailbox sales:orders_in: ") && message.test(e.message), message.source);
  }
  assert.throws(() => mailbox("orders_in", INBOX), /ZN-M107: mailbox id "orders_in" is not <module>:<name>/);
});

// ── The mail/ folder (ZN-M106) ──

test("the mail folder holds one snake_case folder per mail with exactly its three files, an optional text part and an optional test", async () => {
  await withScratch(async (dir) => {
    const three = (name: string): Record<string, string> => ({ [`mail/${name}/${name}.ts`]: "", [`mail/${name}/${name}.html`]: "", [`mail/${name}/${name}.css`]: "" });
    assert.deepEqual(mailFolders(writeModule(join(dir, "none"), { "module.ts": "" })), []);
    assert.deepEqual(mailFolders(writeModule(join(dir, "ok"), { ...three("quote_sent"), ...three("order_done"), "mail/order_done/order_done.test.ts": "", "mail/quote_sent/quote_sent.txt": "" })), ["order_done", "quote_sent"]);
    const cases: readonly [string, Record<string, string>, RegExp][] = [
      ["file", { "mail/quote_sent.ts": "" }, /mail\/quote_sent\.ts is a file/],
      ["name", { ...three("QuoteSent") }, /mail\/QuoteSent is not a snake_case folder name/],
      ["no css", { "mail/quote_sent/quote_sent.ts": "", "mail/quote_sent/quote_sent.html": "" }, /mail\/quote_sent has no quote_sent\.css/],
      ["no html or css", { "mail/quote_sent/quote_sent.ts": "" }, /mail\/quote_sent has no quote_sent\.css, quote_sent\.html/],
      ["extra", { ...three("quote_sent"), "mail/quote_sent/logo.png": "" }, /mail\/quote_sent holds logo\.png, which a mail folder does not have/],
      ["other test", { ...three("quote_sent"), "mail/quote_sent/other.test.ts": "" }, /holds other\.test\.ts/],
      ["other text", { ...three("quote_sent"), "mail/quote_sent/other.txt": "" }, /holds other\.txt/],
      ["nested", { ...three("quote_sent"), "mail/quote_sent/parts/a.html": "" }, /holds parts/],
    ];
    for (const [name, files, message] of cases) {
      assert.throws(() => mailFolders(writeModule(join(dir, name), files)), (e: unknown) => e instanceof Error && e.message.startsWith("ZN-M106: ") && message.test(e.message), name);
    }
  });
});

// ── A build with mail ──

const ROLES = `import { defineRoles } from "@znova/sdk";\nexport default defineRoles({\n  user: { label: "User", help: "Works leads" },\n  manager: { label: "Manager", help: "Manages leads", implies: ["user"] },\n});\n`;

const LEAD = (action: string): string => `import { f, model } from "@znova/sdk";
export const Lead = model("crm:lead", {
  label: "Lead",
  help: "Someone who may buy",
  display: "name",
  fields: {
    name: f.string("Name").help("Who they are").pii(false),
    email: f.email("Email").help("Where to write").pii(),
    note: f.text("Note").help("What they wrote").pii(),
  },
  capabilities: { timeline: { post: "user", internal: "manager" } },
  actions: {
    welcome: {
      label: "Welcome",
      help: "Mails a welcome",
      records: "one",
      roles: ["user"],
      ${action}
      run(lead, ctx) {
        ctx.after.mail("crm:lead_welcome", lead, { key: \`welcome:\${lead.id}\` });
      },
    },
  },
  access: { can: { user: ["read", "create", "update"], manager: "all" } },
});
export function leadFromMail(): unknown {
  return { ops: [] };
}
`;

const WELCOME = (extra = ""): string => `import { mail } from "@znova/sdk";
export const LeadWelcome = mail("crm:lead_welcome", {
  label: "Welcome",
  help: "Greets a new lead",
  model: "crm:lead",
  records: "one",
  stream: "transactional",
  to: "email",
  roles: ["user"],
  subject: "Welcome {name}",
  reads: ["name"],
  ai: "confirm",${extra}
});
`;

const MAILBOXES = (extra = ""): string => `import { mailbox } from "@znova/sdk";
export const LeadsIn = mailbox("crm:leads_in", {
  label: "Leads in",
  help: "Turns mail into leads",
  model: "crm:lead",
  role: "user",
  create: "leadFromMail",
  acknowledge: "crm:lead_welcome",
  writes: ["note", "name", "email"],${extra}
});
`;

function crm(change: Readonly<Record<string, string>> = {}): Record<string, string> {
  return {
    "module.ts": MODULE_TS("crm"),
    "roles.ts": ROLES,
    "models/lead.ts": LEAD('ai: "confirm",\n      sends: ["lead_welcome"],'),
    "mail/lead_welcome/lead_welcome.ts": WELCOME(),
    "mail/lead_welcome/lead_welcome.html": '<z-block name="greeting"><p class="lead">Welcome, <z-field path="name"/>.</p></z-block>\n',
    "mail/lead_welcome/lead_welcome.css": ".lead {\n  color: var(--z-brand-accent);\n}\n",
    "mailboxes.ts": MAILBOXES(),
    ...change,
  };
}

test("a build carries mails, mailboxes, action sends and timeline roles into the manifest", async () => {
  await withScratch(async (dir) => {
    const ok = await build({ dir: writeModule(join(dir, "ok"), crm()) });
    const m = ok.manifest;
    assert.deepEqual(new SchemaSet(SPEC).validate("manifest.schema.json", m), []);
    assert.deepEqual(Object.keys(m).slice(-3), ["mails", "mailboxes", "logic"], "after schedules, before logic, as the engine writes them");
    assert.deepEqual(m.mails?.map((x) => [x.id, x.to, x.roles]), [["crm:lead_welcome", ["email"], ["crm:user"]]]);
    // The files' texts, as the build read them from the folder.
    assert.deepEqual(m.mails?.map((x) => [x.html, x.css, x.text]), [[crm()["mail/lead_welcome/lead_welcome.html"], crm()["mail/lead_welcome/lead_welcome.css"], undefined]]);
    assert.deepEqual(m.mailboxes?.map((x) => [x.id, x.role, x.acknowledge, x.writes]), [["crm:leads_in", "crm:user", "crm:lead_welcome", ["email", "name", "note"]]]);
    const lead = m.models?.find((x) => x.id === "crm:lead");
    assert.deepEqual(lead?.capabilities?.timeline, { post: "crm:user", internal: "crm:manager" });
    assert.deepEqual(lead?.actions?.map((a) => [a.name, a.sends]), [["welcome", ["crm:lead_welcome"]]]);
    assert.ok(m.logic?.exports.includes("leadFromMail"));
  });
});

test("a build refuses a mail folder, mail or mailbox that does not fit, naming the file", async () => {
  await withScratch(async (dir) => {
    const cases: readonly [string, Record<string, string>, RegExp, string?][] = [
      ["wrong id", { "mail/lead_welcome/lead_welcome.ts": WELCOME().replace("crm:lead_welcome", "crm:lead_hello") }, /ZN-M106: mail\/lead_welcome\/lead_welcome\.ts defines crm:lead_hello/],
      ["two mails", { "mail/lead_welcome/lead_welcome.ts": WELCOME() + WELCOME().replace("LeadWelcome", "Other").replace('import { mail } from "@znova/sdk";\n', "") }, /ZN-M106: mail\/lead_welcome\/lead_welcome\.ts exports 2 mail definitions/],
      ["no mailbox", { "mailboxes.ts": "export const x = 1;\n" }, /ZN-M107: mailboxes\.ts exports no mailbox/],
      ["sends with ai auto", { "models/lead.ts": LEAD('ai: "auto",\n      sends: ["lead_welcome"],') }, /ZN-M108: action welcome of crm:lead sends mail and AI could run it without asking/],
      ["empty sends", { "models/lead.ts": LEAD('ai: "confirm",\n      sends: [],') }, /ZN-M108: sends of action welcome of crm:lead is empty/],
      ["data not exported", { "mail/lead_welcome/lead_welcome.ts": WELCOME('\n  data: "welcomeData",') }, /ZN-M039: the logic of crm does not export welcomeData \(data of mail crm:lead_welcome\)/],
      ["create not exported", { "mailboxes.ts": MAILBOXES().replace('"leadFromMail"', '"ticketFromMail"') }, /ZN-M039: the logic of crm does not export ticketFromMail \(create of mailbox crm:leads_in\)/],
      ["foreign role", { "mail/lead_welcome/lead_welcome.ts": WELCOME().replace('roles: ["user"]', 'roles: ["sales:user"]') }, /role of crm:lead_welcome sales:user belongs to module sales, which crm does not depend on/],
      ["foreign acknowledgement", { "mailboxes.ts": MAILBOXES().replace('"crm:lead_welcome"', '"sales:quote_sent"') }, /acknowledgement of crm:leads_in sales:quote_sent belongs to module sales/],
    ];
    for (const [name, change, message] of cases) {
      await assert.rejects(() => build({ dir: writeModule(join(dir, name.replaceAll(" ", "_")), crm(change)) }), message, name);
    }
    const root = writeModule(join(dir, "no_css"), crm());
    rmSync(join(root, "mail/lead_welcome/lead_welcome.css"), { recursive: true, force: true });
    await assert.rejects(() => build({ dir: root }), /ZN-M106: mail\/lead_welcome has no lead_welcome\.css/);
    writeFileSync(join(root, "mail/lead_welcome/lead_welcome.css"), "");
    writeFileSync(join(root, "mail/lead_welcome/notes.md"), "");
    await assert.rejects(() => build({ dir: root }), /ZN-M106: mail\/lead_welcome holds notes\.md/);
  });
});

// ── ctx.after.mail: the send_mail op (ZN-M108) ──

const READS = { state: { k: "enum" } } as const;
const FIELDS = { state: { k: "enum", w: true } } as const;
const PARAMS = { now: 0, today: "2024-01-31", user: "7", company: "3", companies: ["3"], tenant: "1", args: {} } as unknown as Params;
const ONE = { length: 1, cols: { id: BigInt64Array.from([4n]), state: ["draft"] }, valid: {} } as unknown as Batch;

interface Ctx {
  readonly after: { mail(id: unknown, record: unknown, options?: unknown): void; job(effect: unknown): void };
  create(model: string, values: object): unknown;
}

/** Runs one action over order 4 whose `sends` lists `t:quote_sent`. */
function send(body: (order: { readonly id: bigint }, ctx: Ctx) => void, sends: readonly string[] | undefined = ["t:quote_sent"]): unknown {
  return records.action((o: unknown, c: unknown) => body(o as { id: bigint }, c as Ctx), false, "t:order", READS, FIELDS, ONE, PARAMS, sends === undefined ? undefined : { sends });
}

function addresses(n: number): string[] {
  return Array.from({ length: n }, (_, i) => `a${i}@example.com`);
}

test("ctx.after.mail records a send_mail op for a record of the batch, a created record or an id", () => {
  assert.deepEqual(send((o, ctx) => ctx.after.mail("t:quote_sent", o)), { ops: [{ op: "send_mail", mail: "t:quote_sent", record: 4 }] });
  assert.deepEqual(send((_, ctx) => ctx.after.mail("t:quote_sent", 9_007_199_254_740_993n)), { ops: [{ op: "send_mail", mail: "t:quote_sent", record: "9007199254740993" }] });
  const options = { to: ["buyer@example.com"], cc: ["desk@example.org"], bcc: ["archive@mail.example.net"], key: "quote:4", at: 1_795_399_200_000 };
  assert.deepEqual(send((o, ctx) => ctx.after.mail("t:quote_sent", o, options)), { ops: [{ op: "send_mail", mail: "t:quote_sent", record: 4, ...options }] });
  assert.deepEqual(
    send((_, ctx) => ctx.after.mail("t:quote_sent", ctx.create("t:order", {}))),
    { ops: [{ op: "create", model: "t:order", tmp: "new1", values: {} }, { op: "send_mail", mail: "t:quote_sent", record: { tmp: "new1" } }] },
  );
});

test("ctx.after.mail refuses a mail the action's sends leaves out and a malformed record or option", () => {
  assert.throws(() => send((o, ctx) => ctx.after.mail("t:other", o)), /ZN-M108: ctx\.after\.mail: t:other is not in the action's sends \(t:quote_sent\)/);
  const undeclared = (o: unknown, c: unknown): void => (c as Ctx).after.mail("t:quote_sent", o);
  assert.throws(() => records.action(undeclared, false, "t:order", READS, FIELDS, ONE, PARAMS), /ZN-M108: ctx\.after\.mail: t:quote_sent is not in the action's sends \(none\)/);
  let leaked: unknown;
  send((_, ctx) => {
    leaked = (ctx as unknown as { create(m: string, v: object): unknown }).create("t:order", {});
  });
  const cases: readonly [(o: { readonly id: bigint }, ctx: Ctx) => void, RegExp][] = [
    [(o, ctx) => ctx.after.mail({ id: "t:quote_sent" }, o), /give the mail id as a string/],
    [(_, ctx) => ctx.after.mail("t:quote_sent", 4), /the record is a record of the batch, one this run created, or an id/],
    [(_, ctx) => ctx.after.mail("t:quote_sent", { id: 4 }), /the record is a record of the batch/],
    // A plain object with a handle's keys is no created record; a handle another run made is not this run's.
    [(_, ctx) => ctx.after.mail("t:quote_sent", { model: "t:order", tmp: "new1" }), /the record is a record of the batch, one this run created, or an id/],
    // Even once this run made its own new1.
    [(_, ctx) => ctx.after.mail("t:quote_sent", leaked), /the created record new1 is not part of this run/],
    [
      (_, ctx) => {
        (ctx as unknown as { create(m: string, v: object): unknown }).create("t:order", {});
        ctx.after.mail("t:quote_sent", leaked);
      },
      /the created record new1 is not part of this run/,
    ],
    [(o, ctx) => ctx.after.mail("t:quote_sent", o, "quote:4"), /options is an object/],
    [(o, ctx) => ctx.after.mail("t:quote_sent", o, { subject: "Hi" }), /unknown option "subject"/],
    [(o, ctx) => ctx.after.mail("t:quote_sent", o, { to: "a@example.com" }), /to is a list of mail addresses/],
    [(o, ctx) => ctx.after.mail("t:quote_sent", o, { cc: ["a@example.com\r\nBcc: b@example.com"] }), /cc is a list of mail addresses/],
    [(o, ctx) => ctx.after.mail("t:quote_sent", o, { at: -1 }), /at is epoch milliseconds/],
    [(o, ctx) => ctx.after.mail("t:quote_sent", o, { at: 1.5 }), /at is epoch milliseconds/],
    [(o, ctx) => ctx.after.mail("t:quote_sent", o, { key: " " }), /key must be 1 to 200 visible characters/],
  ];
  for (const [body, message] of cases) assert.throws(() => send(body), message, message.source);
  assert.throws(() => send((_, ctx) => ctx.after.job({ job: "t:x" })), /ZN-M053: ctx\.after\.job effects are declared but not run yet/);
});

test("ctx.after.mail takes 50 extra addresses and a 200-character key, and not one more", () => {
  const half = records.MAX_MAIL_EXTRA / 2;
  const at = send((o, ctx) => ctx.after.mail("t:quote_sent", o, { to: addresses(half), bcc: addresses(records.MAX_MAIL_EXTRA - half) })) as { ops: { to: string[] }[] };
  assert.equal(at.ops[0]?.to.length, half);
  assert.throws(
    () => send((o, ctx) => ctx.after.mail("t:quote_sent", o, { to: addresses(half), cc: addresses(records.MAX_MAIL_EXTRA - half), bcc: addresses(1) })),
    /ZN-M108: ctx\.after\.mail: 51 extra addresses, over the 50 one send may add/,
  );
  const key = "é".repeat(records.MAX_MAIL_KEY);
  assert.deepEqual((send((o, ctx) => ctx.after.mail("t:quote_sent", o, { key })) as { ops: { key: string }[] }).ops[0]?.key, key, "counted in characters");
  assert.throws(() => send((o, ctx) => ctx.after.mail("t:quote_sent", o, { key: `${key}x` })), /key must be 1 to 200 visible characters/);
  for (const bad of ["a b", "a\nb", "a\r", "a\u0000b", "a\u200bb", "a\u202eb"]) {
    assert.throws(() => send((o, ctx) => ctx.after.mail("t:quote_sent", o, { key: bad })), /key must be 1 to 200 visible characters/, JSON.stringify(bad));
  }
  assert.ok(records.isMailKey("quote:4:2"));
});

test("addresses are plausible and cannot inject headers, as zn-runtime decides", () => {
  const longest = `${"a".repeat(records.MAX_ADDRESS - "@example.com".length)}@example.com`;
  for (const good of ["a@example.com", "first.last+tag@mail.example.org", longest]) assert.ok(records.isAddress(good), good);
  const bad = [
    "",
    "a",
    "@example.com",
    "a@",
    "a@localhost",
    "a@.example.com",
    "a@example.com.",
    "a@example..com",
    "a@b@example.com",
    "a b@example.com",
    "a@example.com\r\nBcc: x@example.com",
    "a@example.com\n",
    "<a@example.com>",
    '"a"@example.com',
    "a,b@example.com",
    "a;b@example.com",
    "a\\b@example.com",
    "a\ufeff@example.com",
    "a\u0000@example.com",
    "a\u00a0b@example.com",
    "a\u200bb@example.com",
    "a\u202eb@example.com",
    "a@exam\u00adple.com",
    "a\u2028b@example.com",
    "a\ud800@example.com",
    `a${longest}`,
  ];
  for (const address of bad) assert.ok(!records.isAddress(address), JSON.stringify(address));
  assert.equal(records.isAddress(`${"é".repeat(100)}@example.com`), true, "212 bytes");
  assert.equal(records.isAddress(`${"é".repeat(122)}@example.com`), false, "256 bytes, counted in UTF-8 as Rust counts them");
});

/** The limits the SDK applies are the ones the engine and the runtime apply. */
test("the SDK's mail limits equal zn-engine's and zn-runtime's", () => {
  const rust = (file: string, name: string): number => {
    const text = readFileSync(join(REPO, file), "utf8");
    const match = new RegExp(`pub const ${name}: \\w+ = ([0-9_]+(?: \\* [0-9_]+)?);`).exec(text);
    assert.ok(match?.[1] !== undefined, `${name} in ${file}`);
    return match[1].split(" * ").reduce((n, part) => n * Number(part.replaceAll("_", "")), 1);
  };
  const runtime = "crates/zn-runtime/src/call/write_set.rs";
  assert.equal(records.MAX_MAIL_EXTRA, rust(runtime, "MAX_MAIL_EXTRA"));
  assert.equal(records.MAX_MAIL_KEY, rust(runtime, "MAX_MAIL_KEY"));
  assert.equal(records.MAX_ADDRESS, rust(runtime, "MAX_ADDRESS"));
  assert.equal(MAX_MAIL_TO, rust("crates/zn-engine/src/manifest/mail.rs", "MAX_MAIL_TO"));
  assert.equal(MAX_MAIL_EXPIRES_S, rust("crates/zn-engine/src/manifest/mail.rs", "MAX_MAIL_EXPIRES_S"));
  assert.equal(MAX_MAIL_NAME, rust("crates/zn-engine/src/registry/mail.rs", "MAX_MAIL_NAME"));
});

test("ctx.after.mail reads a record's id once, so a getter cannot pass the check with one value and send another", () => {
  let reads = 0;
  const shifty = {
    get id(): unknown {
      reads += 1;
      return reads === 1 ? 9n : "1 OR 1=1";
    },
  };
  assert.deepEqual(send((_, ctx) => ctx.after.mail("t:quote_sent", shifty)), { ops: [{ op: "send_mail", mail: "t:quote_sent", record: 9 }] });
  assert.equal(reads, 1);
});
