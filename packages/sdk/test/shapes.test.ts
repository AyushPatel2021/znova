// A misspelt option stops the build (ZN-M295, decisions 4 "A misspelt option stops the build", #1095): every
// object of options a definition or a field takes refuses a key its contract does not have, whatever the key
// holds, and every function of the public entry that takes one has its shape in `shapes.ts`.

import assert from "node:assert/strict";
import { join } from "node:path";
import { test } from "node:test";

import * as sdk from "../src/index.ts";
import { always, DefinitionError, f } from "../src/index.ts";
import { type Keys, nearest, type Shape } from "../src/shape.ts";
import { CHAIN_OPTIONS, DEFINITIONS, RECIPE_OPTIONS } from "../src/shapes.ts";
import { plainCopy } from "../src/snapshot.ts";
import { build, MODULE_TS, withScratch, writeModule } from "./helpers.ts";

type Make = (input: unknown) => unknown;
/** What one place takes: a valid definition of each sort, together reaching every object of options its shape has. */
interface Sample {
  readonly shape: Shape;
  readonly make: Make;
  readonly valid: readonly unknown[];
  /** Inputs whose options are all known and which the definition refuses for another reason. */
  readonly refused?: readonly (readonly [unknown, RegExp])[];
}

const unknownOption = (message: RegExp) => (error: unknown) => error instanceof DefinitionError && error.code === "ZN-M295" && message.test(error.message);

const call = (name: keyof typeof DEFINITIONS, id?: string): Make => {
  const define = sdk[name] as unknown as (...args: unknown[]) => unknown;
  return (input) => (id === undefined ? define(input) : define(id, input));
};

const HEAD = { label: "Member", help: "Someone who signs in" };
const number = f.string("Number").help("Its number").pii(false);
const text = (label: string) => f.string(label).help(label).pii(false);
const uses = (o: { number: unknown }) => [o.number];
const action = {
  label: "Go",
  help: "Goes on",
  ai: "never",
  records: "many",
  roles: ["user"],
  uses,
  writes: ["number"],
  sends: ["welcome"],
  params: { why: text("Why") },
  when: (o: { active: { is(v: boolean): unknown } }) => o.active.is(true),
  target: ["current", "new"],
};
const rule = { roles: ["user"], ops: ["read"], where: () => always() };

const MEMBER = {
  ...HEAD,
  display: "number",
  order: "number",
  fields: {
    number: number.required(),
    active: f.bool("Active").help("May sign in"),
    roles: f.refMany("t:role", "Roles").help("Roles"),
    company: f.ref("t:company", "Company").help("Works in"),
    companies: f.refMany("t:company", "Companies").help("May work in"),
    zone: text("Zone"),
    logo: f.file("Logo").help("The logo").pii(false),
    places: f.int("Places").help("Decimals"),
    closed: f.date("Closed").help("When it ended").pii(false),
    twice: f.int("Twice").help("Twice the places").computed({ store: true }),
    shout: text("Shout").computed(),
  },
  capabilities: {
    history: true,
    timeline: { post: "user", internal: "user" },
    search: ["number"],
    embed: ["number"],
    files: true,
    analytics: false,
    immutableWhen: (o: { active: { is(v: boolean): unknown } }) => o.active.is(false),
    brand: { logo: "logo", color: "zone", accent: "zone" },
    currency: { code: "number", decimals: "places", symbol: "zone" },
  },
  principal: { login: "number", active: "active", roles: "roles.key", company: "company", companies: "companies", tz: "zone", language: { model: "t:preference", user: "user", path: "language.code" } },
  computes: { twice: { formula: (o: { places: { times(n: number): unknown } }) => o.places.times(2) }, shout: { uses, get: () => "X" } },
  defaults: { zone: { get: () => "UTC" } },
  checks: {
    number_unique: { unique: ["number"], message: "Taken" },
    is_active: { where: (o: { active: { is(v: boolean): unknown } }) => o.active.is(true), message: "Not active" },
    own_company: { caller: (o: { company: { in(v: unknown): unknown } }, me: { companies: unknown }) => o.company.in(me.companies), message: "Not yours", field: "company" },
    each: { uses, test: () => true, message: "No", field: "number" },
    all: { uses, batch: () => [], message: "No", field: "number" },
  },
  suggest: { zone: { uses, get: () => ({}) } },
  actions: { one: { ...action, run: () => undefined }, many: { ...action, batch: () => undefined } },
  access: { can: { user: ["read"] }, rules: { own: rule, all: { restrict: true, where: () => always() } }, follow: "company" },
  person: true,
  retention: { field: "closed", after: 30, action: "delete", min: 10 },
};
const FIELD_ACCESS = { number: { read: ["user"], write: ["user"] } };
const ADDED = {
  fields: { note: text("Note"), loud: text("Loud").computed(), twice: f.int("Twice").help("Twice").computed() },
  computes: { loud: { uses: (o: { note: unknown }) => [o.note], get: () => "X" }, twice: { formula: (o: { places: { times(n: number): unknown } }) => o.places.times(2) } },
  defaults: { note: { get: () => "x" } },
  checks: { each: false },
  access: { can: { "s:user": "all" }, rules: { own: { ...rule, roles: ["s:user"] } } },
  actions: { one: { ...action, roles: ["s:user"], sends: ["s:welcome"], run: () => undefined }, many: { ...action, roles: ["s:user"], sends: ["s:welcome"], batch: () => undefined } },
};
const RECIPES = [
  { kind: "int", min: "1", max: "2", dist: "uniform", null_bp: 1 },
  { kind: "decimal", min: "1", max: "2", dist: "uniform" },
  { kind: "money", min: "1", max: "2", dist: "uniform" },
  { kind: "date", from: 0, to: 1 },
  { kind: "instant", from: 0, to: 1 },
  { kind: "enum", weights: [["a", 1]] },
  { kind: "bool", share_bp: 1 },
  { kind: "text", min: 1, max: 2 },
  { kind: "pick", dist: "zipf" },
  { kind: "pattern", pattern: "{n}" },
  { kind: "fake", fake: "company" },
  { kind: "fn", function: "code" },
];
const VOLUME = { fields: Object.fromEntries(RECIPES.map((r) => [`f_${r.kind}`, r])), children: { lines: { min: 1, max: 2, dist: "normal" } } };
const LETTER = { label: "Welcome", help: "Greets", model: "t:member", records: "one", stream: "transactional", roles: ["user"], subject: "Hi", ai: "never" };

const DEFINED: { readonly [name in keyof typeof DEFINITIONS]: Omit<Sample, "shape"> } = {
  defineModule: { make: call("defineModule"), valid: [{ name: "t", version: "0.1.0", framework: "^0.1", label: "T", summary: "A test", depends: ["a", "b"], bridge: true, disabled: [], language: "fr" }] },
  defineRoles: { make: call("defineRoles"), valid: [{ user: { label: "User", help: "Reads", implies: ["a:user"] } }] },
  defineSchedule: {
    make: call("defineSchedule"),
    valid: [
      {
        name: "nightly",
        label: "Nightly",
        help: "Tidies up",
        cron: "0 2 * * *",
        function: "tidy",
        runAs: "t:user",
        model: sdk.model("t:note", { ...HEAD, fields: { number } }),
        filter: sdk.cond("number", "=", "1"),
        reads: ["number"],
      },
    ],
  },
  extend: { make: call("extend", "t:member"), valid: [ADDED], refused: [[{ ...ADDED, access: { fields: FIELD_ACCESS } }, /ZN-M053/]] },
  extendGenerator: { make: call("extendGenerator", "t:member"), valid: [VOLUME] },
  generator: { make: call("generator", "t:member"), valid: [{ ...VOLUME, trashed: 0.1 }] },
  mail: {
    make: call("mail", "t:welcome"),
    valid: [
      { ...LETTER, to: ["mail"], language: "language", company: "company", from: { path: "owner.mail" }, replies: true, extra: ["user"], reads: ["number"], data: "data", expires: "1h", timeline: true, customize: ["user"] },
      { ...LETTER, to: "mail", records: "many", stream: "campaign", from: "user", list: "news" },
    ],
  },
  mailbox: { make: call("mailbox", "t:inbox"), valid: [{ label: "In", help: "Takes mail", model: "t:member", role: "user", accept: "known", create: "make", reply: "answer", acknowledge: "t:welcome", writes: ["number"] }] },
  model: { make: call("model", "t:member"), valid: [MEMBER, { ...MEMBER, capabilities: { timeline: true } }], refused: [[{ ...MEMBER, access: { fields: FIELD_ACCESS } }, /ZN-M053/]] },
  report: { make: call("report", "t:sheet"), valid: [{ label: "Sheet", help: "Prints", model: "t:member", roles: ["user"], records: "one", language: "language", filename: "Sheet", data: "data", reads: ["number"], customize: ["user"], ai: "never" }] },
  within: { make: call("within"), valid: [{ start: "starts", end: "ends", from: "2026-01-01", to: "2026-02-01" }] },
};
const CHAINED: { readonly [method in keyof typeof CHAIN_OPTIONS]: Omit<Sample, "shape"> } = {
  pii: { make: (o) => text("A").pii(o as never), valid: [{ sensitive: true, lookup: true, ai: false, erase: "x" }, true] },
  computed: { make: (o) => text("A").computed(o as never), valid: [{ store: false }] },
  sequence: {
    make: (o) => text("A").sequence(o as never),
    valid: [
      { kind: "gapless", format: "{yy}-{n}", reset: "year", scope: ["company"], date: "day", assign: { when: { state: ["done"] } }, start: 2 },
      { format: "{n}", assign: "create" },
    ],
  },
};
/** The arguments of each recipe builder before its options: those with a distribution, and the others. */
const DRAWN: { readonly [builder: string]: readonly unknown[] } = { int: [1, 2], decimal: ["1", "2"], money: ["1", "2"], pick: [] };
const PLAIN: { readonly [builder: string]: readonly unknown[] } = { date: [0, 1], instant: [0, 1], enum: [{ a: 1 }], bool: [0.5], text: [1, 2], pattern: ["{n}"], fake: ["company"], fn: ["code"] };
const built = (name: string, args: readonly unknown[]): Make => (o) => (sdk.recipe as unknown as Record<string, (...a: unknown[]) => unknown>)[name]?.(...args, o);

const SAMPLES: readonly (readonly [string, Sample])[] = [
  ...Object.entries(DEFINED).map(([name, s]) => [name, { shape: DEFINITIONS[name as keyof typeof DEFINITIONS], ...s }] as const),
  ...Object.entries(CHAINED).map(([name, s]) => [`.${name}()`, { shape: CHAIN_OPTIONS[name as keyof typeof CHAIN_OPTIONS], ...s }] as const),
  ...Object.entries(DRAWN).map(([name, args]) => [`recipe.${name}`, { shape: RECIPE_OPTIONS.drawn, make: built(name, args), valid: [{ dist: "zipf", null: 0.5 }] }] as const),
  ...Object.entries(PLAIN).map(([name, args]) => [`recipe.${name}`, { shape: RECIPE_OPTIONS.plain, make: built(name, args), valid: [{ null: 0.5 }] }] as const),
];

// ── Walking a shape beside a valid definition ──

/** A place where the shape wants an object: the options it is closed to (none for a map of names), and the other kind of value it takes. */
type Level = { readonly path: readonly string[]; readonly closed: Keys | undefined; readonly or: string | undefined };
type Bag = Readonly<Record<string, unknown>>;

function levels(shape: Shape, value: unknown, path: readonly string[] = []): Level[] {
  if (shape === "any" || typeof value !== "object") return [];
  const bag = value as Bag;
  const under = (shapes: (key: string) => Shape): Level[] => Object.keys(bag).flatMap((key) => levels(shapes(key), bag[key], [...path, key]));
  if ("each" in shape) return [{ path, closed: undefined, or: undefined }, ...under(() => shape.each)];
  const closed = "keys" in shape ? shape.keys : "forms" in shape ? Object.entries(shape.forms).find(([form]) => bag[form] !== undefined)?.[1] : shape.of[String(bag[shape.tag])];
  assert.ok(closed !== undefined, `the sample at ${path.join(".")} has a form of its shape`);
  return [{ path, closed, or: "keys" in shape ? shape.or : undefined }, ...under((key) => closed[key] ?? "any")];
}

/** Every closed set of options a shape holds. */
function closedSets(shape: Shape): Keys[] {
  if (shape === "any") return [];
  if ("each" in shape) return closedSets(shape.each);
  const sets = "keys" in shape ? [shape.keys] : Object.values("forms" in shape ? shape.forms : shape.of);
  return sets.flatMap((keys) => [keys, ...Object.values(keys).flatMap(closedSets)]);
}

/** `value` with what is at `path` changed, everything beside it kept as it is. */
function changed(value: unknown, path: readonly string[], change: (at: unknown) => unknown): unknown {
  const [key, ...rest] = path;
  return key === undefined ? change(value) : { ...(value as Bag), [key]: changed((value as Bag)[key], rest, change) };
}

test("every_option_object_refuses_a_misspelt_key: at every level of every definition, whatever the key holds", () => {
  for (const [name, { shape, make, valid, refused = [] }] of SAMPLES) {
    for (const input of valid) make(input);
    for (const [input, why] of refused) assert.throws(() => make(input), why, name);
    const seen = new Set<Keys>();
    for (const input of [...valid, ...refused.map(([i]) => i)]) {
      for (const { path, closed, or } of levels(shape, input)) {
        const at = `${name} at ${path.join(".") || "the root"}`;
        const withKey = (key: string, held: unknown) => () => make(changed(input, path, (o) => ({ ...(o as Bag), [key]: held })));
        if (closed !== undefined) {
          seen.add(closed);
          // A function and `undefined` are refused too, and never mistaken for a method every object has.
          for (const held of [1, undefined, () => 1]) assert.throws(withKey("zz_none", held), unknownOption(/has an unknown option "zz_none"/), `${at}: ${String(held)}`);
          for (const key of ["constructor", "toString"]) assert.throws(withKey(key, 1), unknownOption(new RegExp(`has an unknown option "${key}"`)), `${at}: ${key}`);
        }
        for (const other of [true, 3, null, [], "create", () => 1]) {
          if (typeof other === or) continue;
          assert.throws(() => make(changed(input, path, () => other)), unknownOption(/ is (?:true|3|null|a list|"create"|a function), not an object /), `${at}: ${String(other)}`);
        }
      }
    }
    assert.deepEqual(closedSets(shape).filter((keys) => !seen.has(keys)), [], `the samples of ${name} reach every object of options`);
  }
});

/** The functions of the public entry that take no definition and no object of options, each with the reason. */
const DEFINE_NOTHING: Readonly<Record<string, string>> = {
  DefinitionError: "an error class",
  always: "takes nothing",
  never: "takes nothing",
  today: "takes nothing",
  and: "takes conditions",
  or: "takes conditions",
  not: "takes one condition",
  cond: "takes a path, an operator and a value",
  ctx: "takes the name of a context value",
  date: "takes a relative date as text",
};
/** The methods of a field chain that take no object of options. */
const CHAIN_PLAIN = ["constructor", "help", "required", "readonly", "index", "secret", "default", "max", "currency", "onDelete", "inverse", "maxBytes", "mime", "subject", "untrusted"];

test("every_define_function_has_a_shape, and so has every chain method and recipe builder that takes options", () => {
  const functions = Object.entries(sdk).flatMap(([name, value]) => (typeof value === "function" ? [name] : []));
  for (const name of functions) {
    assert.ok(Object.hasOwn(DEFINITIONS, name) !== Object.hasOwn(DEFINE_NOTHING, name), `${name}: give it a shape in DEFINITIONS, or a reason in DEFINE_NOTHING`);
  }
  assert.deepEqual([...Object.keys(DEFINITIONS), ...Object.keys(DEFINE_NOTHING)].filter((name) => !functions.includes(name)), [], "no entry without its function");
  const methods = Object.getOwnPropertyNames(Object.getPrototypeOf(number)).sort();
  assert.deepEqual([...Object.keys(CHAIN_OPTIONS), ...CHAIN_PLAIN].sort(), methods, "a new method of a field chain takes options (CHAIN_OPTIONS) or none (CHAIN_PLAIN)");
  assert.deepEqual([...Object.keys(DRAWN), ...Object.keys(PLAIN)].sort(), Object.keys(sdk.recipe).sort(), "a new recipe builder takes its options through RECIPE_OPTIONS");
});

// ── Forms, names and near keys ──

const order = (sections: object): unknown => sdk.model("t:order", { ...HEAD, fields: { number, total: f.int("Total").help("Total").computed() }, computes: { total: { uses, get: () => 1 } }, ...sections } as never);
const check = (entry: object): unknown => order({ checks: { c: entry } });
const compute = (entry: object): unknown => order({ computes: { total: entry } });

test("a_key_of_another_form_is_refused, and one holding undefined is absent", () => {
  assert.throws(() => check({ unique: ["number"], message: "m", field: "number" }), unknownOption(/model t:order\.checks\.c has an unknown option "field" beside unique\n {2}fix: use unique, message$/));
  assert.throws(() => check({ test: () => true, uses, message: "m", feild: "number" }), unknownOption(/checks\.c has an unknown option "feild"\n {2}fix: did you mean field\? use uses, test, message, field$/));
  assert.throws(() => check({ unique: ["number"], message: "m", zz: undefined }), unknownOption(/has an unknown option "zz"\n/));
  assert.throws(() => compute({ formula: () => 1, uses }), unknownOption(/computes\.total has an unknown option "uses" beside formula/));
  check({ unique: ["number"], message: "m", where: undefined, field: undefined });
  compute({ uses, get: () => 1, formula: undefined });
  // No form or two: the definition's own refusal, after any key no form has.
  assert.throws(() => check({ message: "m" }), /ZN-M047: check c of t:order has no form/);
  assert.throws(() => check({ unique: ["number"], where: () => always(), message: "m" }), /ZN-M047: check c of t:order has unique and where/);
  assert.throws(() => check({ wher: () => always(), message: "m" }), unknownOption(/has an unknown option "wher"\n {2}fix: did you mean where\?/));
  assert.throws(() => compute({ formula: () => 1, uses, get: () => 1 }), /ZN-M047: computes\.total of t:order has get and formula/);
  const go = { label: "Go", help: "Goes", ai: "never" };
  assert.throws(() => order({ actions: { go: { ...go, run: () => undefined, batch: () => undefined } } }), /ZN-M047: action go of t:order needs exactly one of run and batch/);
  assert.throws(() => order({ actions: { go: { ...go, run: () => undefined, role: ["user"] } } }), unknownOption(/actions\.go has an unknown option "role"\n {2}fix: did you mean roles\?/));
});

test("names_of_the_author_are_free", () => {
  sdk.defineRoles({ label: { label: "L", help: "H" }, constructor: { label: "C", help: "H" } } as never);
  order({ checks: { capabilities: { unique: ["number"], message: "m" } }, actions: { field: { label: "Go", help: "Goes", ai: "never", run: () => undefined } } });
});

test("an object the SDK made is no object of options", () => {
  const made = sdk.model("t:note", { ...HEAD, fields: { number } });
  assert.throws(() => order({ capabilities: made }), unknownOption(/capabilities has an unknown option "kind"/));
  assert.throws(() => order({ capabilities: number }), /ZN-M036: model t:order\.capabilities is not a plain object/);
});

test("a getter of an option object is refused and never runs (ZN-M036)", () => {
  const ran: string[] = [];
  const got = (key: string): object => Object.defineProperty({}, key, { enumerable: true, get: () => (ran.push(key), undefined) });
  const places: readonly (readonly [string, () => unknown])[] = [
    [".pii", () => text("A").pii(got("ai"))],
    [".computed", () => text("A").computed(got("store"))],
    [".sequence", () => text("A").sequence(got("format") as never)],
    ["within", () => sdk.within(got("start") as never)],
    ["recipe.int", () => sdk.recipe.int(1, 2, got("dist"))],
    ["recipe.text", () => sdk.recipe.text(1, 2, got("null") as never)],
    ["a check's form", () => check(got("where"))],
  ];
  for (const [name, define] of places) assert.throws(define, /ZN-M036: .* is a getter or setter/, name);
  assert.deepEqual(ran, []);
});

test("nearest names the option a misspelt key means, and nothing when it is near none", () => {
  const known = ["history", "timeline", "search", "embed", "files", "analytics", "immutableWhen", "ai", "min"];
  const cases: readonly (readonly [string, string | undefined])[] = [
    ["histroy", "history"],
    ["History", "history"],
    ["immutable_when", "immutableWhen"],
    ["immutable-when", "immutableWhen"],
    ["file", "files"],
    ["serch", "search"],
    ["analytix", "analytics"],
    ["colour", undefined],
    ["hist", undefined],
    // Under four letters, a swap only.
    ["ia", "ai"],
    ["id", undefined],
    ["mni", "min"],
    ["max", undefined],
    ["", undefined],
    ["x".repeat(100_000), undefined],
  ];
  for (const [key, want] of cases) assert.equal(nearest(key, known), want, key.slice(0, 20));
});

// ── The file of the fault, in the real sandbox ──

const LEAD = (extra = ""): string => `import { f, model } from "@znova/sdk";
export const Lead = model("crm:lead", {
  label: "Lead",
  help: "A possible sale",
  fields: { name: f.string("Name").help("Who it is").pii(false) },${extra}
});
`;
const ONE_MAIL = { ...LETTER, model: "crm:lead", to: "mail", zzz: 1 };
const ONE_REPORT = { label: "S", help: "Prints", model: "crm:lead", roles: ["user"], records: "one", ai: "never", zzz: 1 };
const defined = (name: string, ...args: readonly unknown[]): string => `import { ${name} } from "@znova/sdk";\n\nexport const D = ${name}(${args.map((a) => JSON.stringify(a)).join(", ")} as never);\n`;
/** A model file that takes its one field from `file`. */
const TAKING = (file: string): string => `import { model } from "@znova/sdk";\nimport { NAME } from "${file}";\nexport const Lead = model("crm:lead", { label: "Lead", help: "A possible sale", fields: { name: NAME } });\n`;
const NAME = `import { f } from "@znova/sdk";\n\nexport const NAME = f.string("Name").help("Who it is")`;

test("the_caller_stays_in_the_stack however deep the fault is: V8 keeps ten frames and the copy takes one per level", () => {
  let shape: Shape = { keys: { a: "any" } };
  let value: unknown = { b: 1 };
  for (let level = 0; level < 20; level += 1) {
    shape = { keys: { a: shape } };
    value = { a: value };
  }
  assert.throws(
    () => plainCopy(value, "x", shape),
    (error: unknown) => unknownOption(/ x(\.a){20} has an unknown option "b"/)(error) && /\/shapes\.test\.ts:\d/.test(String((error as Error).stack)),
  );
});

test("the_file_is_named, once, with its line: the file of the fault, not the one imported", async () => {
  const cases: readonly (readonly [string, Readonly<Record<string, string>>, string])[] = [
    ["model", { "models/lead.ts": LEAD("\n  capabilities: { histroy: true } as never,") }, 'models/lead.ts:2: model crm:lead.capabilities has an unknown option "histroy"\n  fix: did you mean history? use history, timeline, '],
    ["roles", { "roles.ts": `import { defineRoles } from "@znova/sdk";\nexport default defineRoles({ user: { label: "U", help: "H", imples: [] } } as never);\n` }, 'roles.ts:2: the roles.user has an unknown option "imples"'],
    ["schedules", { "schedules.ts": defined("defineSchedule", { name: "n", zzz: 1 }) }, 'schedules.ts:3: a schedule definition has an unknown option "zzz"'],
    ["mail", { "mail/hi/hi.html": "<p>Hi</p>", "mail/hi/hi.css": "", "mail/hi/hi.ts": defined("mail", "crm:hi", ONE_MAIL) }, 'mail/hi/hi.ts:3: mail crm:hi has an unknown option "zzz"'],
    ["mailboxes", { "mailboxes.ts": defined("mailbox", "crm:in", { zzz: 1 }) }, 'mailboxes.ts:3: mailbox crm:in has an unknown option "zzz"'],
    ["reports", { "reports/sheet/sheet.html": "<p>Hi</p>", "reports/sheet/sheet.ts": defined("report", "crm:sheet", ONE_REPORT) }, 'reports/sheet/sheet.ts:3: report crm:sheet has an unknown option "zzz"'],
    ["generators", { "generators/lead.ts": defined("generator", "crm:lead", { fields: {}, zzz: 1 }) }, 'generators/lead.ts:3: generator crm:lead has an unknown option "zzz"'],
    ["module", { "module.ts": MODULE_TS("crm").replace('{"name"', '{"dependss":[],"name"') }, 'module.ts:2: the module definition has an unknown option "dependss"'],
    // The import runs the file in lib/ first: the topmost frame is its own, whatever file the loader imported.
    ["an imported file", { "lib/parts.ts": `${NAME}.pii({ sensitiv: true } as never);\n`, "models/lead.ts": TAKING("../lib/parts.ts") }, 'lib/parts.ts:3: .pii() has an unknown option "sensitiv"'],
    // The deepest place of today's contract that holds options.
    ["four levels deep", { "models/lead.ts": LEAD('\n  access: { rules: { own: { roles: ["user"], wher: 1 } } } as never,') }, 'models/lead.ts:2: model crm:lead.access.rules.own has an unknown option "wher"'],
    ["a file name with a space", { "lib/a part.ts": `${NAME}.pii(false).computed({ stored: false } as never);\n`, "models/lead.ts": TAKING("../lib/a part.ts") }, 'lib/a part.ts:3: .computed() has an unknown option "stored"\n  fix: did you mean store? use store'],
  ];
  await withScratch(async (dir) => {
    for (const [name, files, message] of cases) {
      const root = writeModule(join(dir, name.replaceAll(" ", "_")), { "module.ts": MODULE_TS("crm"), "models/lead.ts": LEAD(), ...files });
      await assert.rejects(
        () => build({ dir: root }),
        (error: unknown) => {
          assert.ok(error instanceof DefinitionError, name);
          assert.equal(error.code, "ZN-M295", `${name}: ${error.message}`);
          assert.ok(error.message.startsWith(`ZN-M295: ${message}`), `${name}: ${error.message}`);
          assert.equal(error.message.split(".ts:").length, 2, `${name}: the file once`);
          return true;
        },
      );
    }
  });
});
