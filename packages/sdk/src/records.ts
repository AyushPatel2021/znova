// Write per record, run per batch (decisions 4 "Module authoring"): the loops the generated glue of a
// logic bundle calls. A section function takes one record; these functions call it over the whole batch
// inside one sandbox call and turn the results into the column, violation and write-set contract of
// decisions 2.1 and 2.2.
//
// Records are instances of a class built once per call site from its shape (the paths `uses` declares,
// with their kinds): prototype getters over the batch columns, no Proxy around one, nothing copied until a field is
// read. Inside actions the class also has setters, which record into the write set (read your writes:
// a field reads back what was assigned). Values follow decisions 2.1 ("Values in logic").
//
// An SDK library (`libraries.ts`): inlined into the bundle in its own scope, so no imports but types and
// the hardener, and the same file runs under node:test. Decimal arithmetic for formulas is passed in
// (`Decimal`).
//
// Every class a record, a draft or a related record is an instance of is hardened when it is made
// (`harden.ts`): the class, its prototype with its getter and setter functions, and the base classes. A
// record is frozen and keeps its state in private fields, so with its classes hardened nothing a compute
// reaches from a record is a place an action could have stored a function (review of #119, round 3).

import type { Batch, Column, ColumnsResult, Nested, OpenJson, Params, TextColumn, Violation, WriteOp, WriteSet } from "./logic-types.ts";
import type { FormulaJson } from "./formula.ts";
import type { Parsed, Rounding } from "./decimal.ts";
import { hardener } from "./harden.ts";

/** The kinds of decisions 2.1; `file` never reaches logic. */
export type Kind =
  | "string" | "text" | "rich_text" | "email" | "phone" | "url" | "enum" | "decimal" | "money"
  | "bool" | "int" | "date" | "datetime" | "json" | "ref" | "ref_many" | "children" | "file";

/** One field of a shape: its kind, the fields loaded through it, and how an action may write it. */
export interface Col {
  readonly k: Kind;
  /** Fields loaded through a relation (a nested batch); absent: only ids. */
  readonly s?: Shape;
  /** Writable by actions: not computed. A read-only field is the server's to refuse (another module's). */
  readonly w?: true;
  /** The target model of a relation. */
  readonly t?: string;
  /** The `ref` field of the target that points back (`children`). */
  readonly inv?: string;
  /**
   * A relation's target fields the module sees that `s` leaves out (all of them when `s` is absent):
   * reading one through the relation throws ZN-M052, at any depth, never `undefined`.
   */
  readonly a?: readonly string[];
}

/** The fields a call loads or may write, by name. */
export interface Shape {
  readonly [field: string]: Col;
}

/** What formulas use of the decimal library, passed in by the glue (`@znova/sdk/decimal`). */
export interface Decimal {
  isDecimal(text: string): boolean;
  parseDecimal(text: string): Parsed;
  formatDecimal(value: Parsed): string;
  addParsed(x: Parsed, y: Parsed): Parsed;
  subParsed(x: Parsed, y: Parsed): Parsed;
  mulParsed(x: Parsed, y: Parsed, scale: number, mode?: Rounding): Parsed;
  divParsed(x: Parsed, y: Parsed, scale: number, mode?: Rounding): Parsed;
  roundParsed(x: Parsed, scale: number, mode?: Rounding): Parsed;
  sumParsed(values: readonly Parsed[]): Parsed;
}

/**
 * A formula operand: a field's text, unparsed until an operation takes it (so text no operation reaches
 * is never checked: an operation with an operand without a value has none, whatever the other holds), a
 * parsed value, or null for none.
 */
type Operand = string | Parsed | null;

type Node = (row: Record<string, unknown>) => Operand;

const CODE_WRITE = "ZN-M055";
const CODE_MAIL = "ZN-M108";
const CODE_READ = "ZN-M052";
const CODE_COMPANIES_PAGE = "ZN-L620";
/** A malformed `ctx.open`: a second one in a run, an undeclared target, a record with a filter (decisions 2.2). */
const CODE_OPEN = "ZN-L633";
/** A cut to the currency evaluated without its decimals: the glue passes none (internal). */
const CODE_NO_DECIMALS = "ZN-S360";
/** A currency's decimals outside 0 to 18. */
const CODE_DECIMALS = "ZN-S363";
/** A record whose currency has no decimals: no currency, or one the caller cannot read. */
const CODE_NO_CURRENCY = "ZN-H411";
/** A sum of children's money that mixes currencies. */
const CODE_MIXED = "ZN-H871";
/** The most decimals a currency declares (decisions 7.20 part 2). */
const MAX_CURRENCY_DECIMALS = 18;

/** An id as decimal text. */
const DIGITS = /^-?[0-9]+$/;
/** A zero divisor's text: the division has no value. */
const ZERO = /^-?0(?:\.0*)?$/;

// ── Built-ins captured when the library loads ──
// The bundle opens with the SDK libraries, so these lines run before any module code, which shares the
// realm and could replace a static (`Object.hasOwn`), a constructor (`globalThis.WeakMap`) or a prototype
// method (`WeakMap.prototype.get`) before a formula runs. Every static and constructor this file calls is
// one of these (the error constructors, `String`, `Number` and `Proxy` too); on every path (row classes,
// related records, formulas, the columns returned, checks, actions and their write sets, mail options,
// `frozen`) every method call is too, uncurried, lists, sets and the glue's data are walked by index, never
// iterated, spread or destructured (that calls the realm's array iterator), keys a glue-made object may not
// own are read with `hasOwn`, and property descriptors have no prototype (`Bare`). Decisions 4 "Module code
// cannot replace what the bundle's libraries call" says what stays open until the realm's intrinsics are
// frozen.
const { freeze, hasOwn, entries, keys, getPrototypeOf, setPrototypeOf, getOwnPropertyNames, getOwnPropertySymbols } = Object;
const objectPrototype = Object.prototype;
const arrayPrototype = Array.prototype;
/**
 * A property descriptor without a prototype (`{ __proto__: null, get }`): defining a property reads its
 * `get`, `set`, `value`, `writable`, `enumerable` and `configurable` through the prototype chain, so a
 * descriptor with Object.prototype would take whatever module code put there.
 */
interface Bare extends PropertyDescriptor {
  readonly __proto__: null;
}
const defineProperty = Object.defineProperty as <T>(target: T, key: PropertyKey, descriptor: Bare) => T;
const { isArray } = Array;
const { isSafeInteger, isInteger, isFinite } = Number;
const { stringify, parse: parseJson } = JSON;
const { get: reflectGet, apply: reflectApply } = Reflect;
const BigIntOf = BigInt;
const WeakMapOf = WeakMap;
const MapOf = Map;
const SetOf = Set;
const ArrayOf = Array;
const Uint8ArrayOf = Uint8Array;
const Int32ArrayOf = Int32Array;
const Float64ArrayOf = Float64Array;
const BigInt64ArrayOf = BigInt64Array;
const callOf = Function.prototype.call;
const bindOf = Function.prototype.bind;
/** `method` as a function of its receiver (`weakGet(map, key)` for `map.get(key)`), which looks nothing up when called. */
function uncurry<T, A extends unknown[], R>(method: (this: T, ...args: A) => R): (self: T, ...args: A) => R {
  return bindOf.call(callOf, method) as (self: T, ...args: A) => R;
}
const weakGet = uncurry(WeakMap.prototype.get) as <K extends WeakKey, V>(map: WeakMap<K, V>, key: K) => V | undefined;
const weakSet = uncurry(WeakMap.prototype.set) as <K extends WeakKey, V>(map: WeakMap<K, V>, key: K, value: V) => WeakMap<K, V>;
const mapGet = uncurry(Map.prototype.get) as <K, V>(map: Map<K, V>, key: K) => V | undefined;
const mapSet = uncurry(Map.prototype.set) as <K, V>(map: Map<K, V>, key: K, value: V) => Map<K, V>;
const push = uncurry(Array.prototype.push) as <T>(list: T[], item: T) => number;
const indexOf = uncurry(String.prototype.indexOf) as (text: string, search: string, from?: number) => number;
const slice = uncurry(String.prototype.slice) as (text: string, start: number, end?: number) => string;
const exec = uncurry(RegExp.prototype.exec) as (re: RegExp, text: string) => RegExpExecArray | null;
const setAdd = uncurry(Set.prototype.add) as <T>(set: Set<T>, item: T) => Set<T>;
const setHas = uncurry(Set.prototype.has) as <T>(set: ReadonlySet<T>, item: T) => boolean;
const setDelete = uncurry(Set.prototype.delete) as <T>(set: Set<T>, item: T) => boolean;
const charCodeAt = uncurry(String.prototype.charCodeAt) as (text: string, at: number) => number;
const ErrorOf = Error;
const TypeErrorOf = TypeError;
const StringOf = String;
const NumberOf = Number;
const ProxyOf = Proxy;
/** Freezes a graph all the way down (`harden.ts`), with the built-ins captured above. */
const harden = hardener();

/** One batch level as rows see it: columns and validity. */
interface Frame {
  readonly length: number;
  readonly cols: Readonly<Record<string, Column>>;
  readonly valid: Readonly<Record<string, Uint8Array>>;
}

function valid(bits: Uint8Array | undefined, i: number): boolean {
  return bits === undefined || (((bits[i >> 3] ?? 0) >> (i & 7)) & 1) === 1;
}

function fail(code: string, message: string): Error {
  return new ErrorOf(`${code}: ${message}`);
}

// ── Rows ──

// A record's frame and row, and a draft's recorder and own writes, are private fields of these two classes,
// never properties: a property would be readable by module code (`row.r.ops` is the write set), assigning
// it would run a setter module code put on `Object.prototype` (a forged frame), and a field named `f`,
// `i`, `r` or `o` would collide with it. The readers are taken in the static blocks and live only here.
let frameOf!: (record: RecordBase) => Frame;
/** Whether `v` is a record of a batch, by its private field: never by a key it has. */
let isRecord!: (v: object) => v is RecordBase;
let rowOf!: (record: RecordBase) => number;
let relationsOf!: (record: RecordBase) => Record<string, unknown>;
let recorderOf!: (draft: DraftBase) => Recorder;
let writtenOf!: (draft: DraftBase) => Record<string, unknown>;
/** The id a related record's handle holds, `undefined` for any other object (`HandleBase`). */
let handleId!: (v: object) => bigint | undefined;

/** What every record instance holds: the batch level it reads and its row there. */
class RecordBase {
  readonly #f: Frame;
  readonly #i: number;
  /** The related records read through each relation, by field: kept here, so the record stays frozen. */
  readonly #rel = { __proto__: null } as unknown as Record<string, unknown>;
  constructor(frame: Frame, i: number) {
    this.#f = frame;
    this.#i = i;
  }
  static {
    frameOf = (record) => record.#f;
    rowOf = (record) => record.#i;
    relationsOf = (record) => record.#rel;
    isRecord = (v): v is RecordBase => #f in v;
  }
}

/** What every action draft holds besides: the run's recorder and what the action wrote (read your writes). */
class DraftBase extends RecordBase {
  readonly #r: Recorder;
  readonly #o: Record<string, unknown> = {};
  constructor(frame: Frame, i: number, rec: Recorder) {
    super(frame, i);
    this.#r = rec;
  }
  static {
    recorderOf = (draft) => draft.#r;
    writtenOf = (draft) => draft.#o;
  }
}
harden(RecordBase);
harden(DraftBase);

type Base = RecordBase;
type RowClass = new (frame: Frame, i: number) => Base;
/** Row classes by shape, then by the model's fields the shape leaves out (`NONE` when not given). */
const classes = new WeakMapOf<Shape, WeakMap<readonly string[], RowClass>>();
const idOnly: Shape = freeze({});
const NONE: readonly string[] = freeze([]);
/**
 * The system columns besides `id` (`SYSTEM_COLUMN_NAMES`; a test compares them). A record whose `uses`
 * leaves one out throws ZN-M052 on reading it, as for a field, never `undefined`.
 */
export const SYSTEM_VALUES: readonly string[] = freeze(["version", "created_at", "updated_at", "created_by", "updated_by"]);
const SYSTEM_NAMES = setOf(SYSTEM_VALUES);

/** Compiled formulas, by formula and decimal library, and by money context when there is one. */
const formulas = new WeakMapOf<FormulaJson, WeakMap<Decimal, Compiled>>();

/** The getter of one field, specialised by kind. */
function getter(name: string, col: Col): (this: Base) => unknown {
  // Own keys only: a key the glue left out must not be read from a patched Object.prototype.
  const sub = hasOwn(col, "s") ? col.s : undefined;
  const absent = hasOwn(col, "a") ? (col.a ?? NONE) : NONE;
  switch (col.k) {
    case "bool":
      return function (this: Base) {
        const f = frameOf(this);
        const i = rowOf(this);
        const c = f.cols[name] as Uint8Array;
        return valid(f.valid[name], i) ? c[i] === 1 : null;
      };
    case "int":
    case "date":
    case "datetime":
      return function (this: Base) {
        const f = frameOf(this);
        const i = rowOf(this);
        const c = f.cols[name] as BigInt64Array | Int32Array | Float64Array;
        return valid(f.valid[name], i) ? (c[i] ?? null) : null;
      };
    case "json":
      return function (this: Base) {
        const text = (frameOf(this).cols[name] as TextColumn)[rowOf(this)];
        return text == null ? null : (parseJson(text) as unknown);
      };
    case "ref":
      if (sub === undefined) {
        return function (this: Base) {
          const f = frameOf(this);
          const i = rowOf(this);
          const c = f.cols[name] as BigInt64Array;
          return valid(f.valid[name], i) ? handle(c, c[i] ?? 0n) : null;
        };
      }
      return relation(name, sub, true, true, absent);
    case "ref_many":
    case "children":
      // A child belongs to one parent, so only ref_many can name a record twice.
      return relation(name, sub ?? idOnly, false, col.k === "ref_many", absent);
    default:
      return function (this: Base) {
        const v = (frameOf(this).cols[name] as TextColumn)[rowOf(this)];
        return v ?? null;
      };
  }
}

/** Identity maps of one call: per column (a batch level), the object of each id read through it. */
const identities = new WeakMapOf<object, Map<bigint, object>>();

/** The one object of `id` among the records read through `at` (a column or a nested batch). */
function identity<T extends object>(at: object, id: bigint, make: () => T): T {
  let known = weakGet(identities, at);
  if (known === undefined) {
    known = new MapOf();
    weakSet(identities, at, known);
  }
  const found = mapGet(known, id);
  if (found !== undefined) return found as T;
  const made = make();
  mapSet(known, id, made);
  return made;
}

/** A related record known only by id: one object per id read through column `at`. */
function handle(at: object, id: bigint): { readonly id: bigint } {
  return identity(at, id, () => new Handle(id));
}

/** The rows of a nested batch owned by row `i`: one (or null) for a `ref`, a list otherwise. */
function relation(name: string, shape: Shape, single: boolean, shared: boolean, absent: readonly string[]): (this: Base) => unknown {
  const Row = rowClass(shape, absent);
  return function (this: Base) {
    const known = relationsOf(this);
    if (hasOwn(known, name)) return known[name];
    const i = rowOf(this);
    const nested = frameOf(this).cols[name] as Nested;
    const from = nested.offsets[i] ?? 0;
    const to = nested.offsets[i + 1] ?? 0;
    const ids = shared ? (nested.cols["id"] as BigInt64Array | undefined) : undefined;
    const rows: Base[] = [];
    // A record reached through a ref or ref_many is the same object for every row of the batch.
    for (let j = from; j < to; j += 1) push(rows, ids === undefined ? new Row(nested, j) : identity(nested, ids[j] ?? 0n, () => new Row(nested, j)));
    const value = single ? (rows[0] ?? null) : freeze(rows);
    put(known, name, value);
    return value;
  };
}

/**
 * The read-only record class of `shape`, built once per call site. `absent` names the model's fields the
 * shape leaves out: reading one throws ZN-M052 (as in action drafts), never `undefined`, which a check
 * would pass on and a compute would turn into a wrong value. The runtime loads only what `uses` declares.
 */
export function rowClass(shape: Shape, absent: readonly string[] = NONE): RowClass {
  let byAbsent = weakGet(classes, shape);
  if (byAbsent === undefined) {
    byAbsent = new WeakMapOf();
    weakSet(classes, shape, byAbsent);
  }
  const found = weakGet(byAbsent, absent);
  if (found !== undefined) return found;
  const Row: RowClass = class extends RecordBase {
    // Written out: a default derived constructor may spread its arguments through the array iterator.
    constructor(frame: Frame, i: number) {
      super(frame, i);
      // Frozen: module code cannot add a property to a record (its state is in private fields).
      freeze(this);
    }
  };
  const proto = Row.prototype as object;
  defineProperty(proto, "id", { __proto__: null, get: idGetter });
  const fields = entries(shape);
  for (let i = 0; i < fields.length; i += 1) {
    // By index, never destructured: `[name, col] = ...` would call the realm's array iterator, which module
    // code could replace to rename a field of a shape cached for every later formula.
    const field = fields[i];
    const name = field?.[0] ?? "";
    const col: Col = field?.[1] ?? { k: "string" };
    defineProperty(proto, name, { __proto__: null, get: getter(name, col) });
  }
  for (let i = 0; i < absent.length; i += 1) {
    const name = absent[i] ?? "";
    if (hasOwn(shape, name)) continue;
    defineProperty(proto, name, {
      __proto__: null,
      get() {
        throw fail(CODE_READ, undeclared(name));
      },
    });
  }
  refuseSystem(proto, shape);
  // No field but system columns: the module may not see the model, so `absent` cannot be relied on to name its fields.
  if (onlySystem(fields)) refuseAll(proto, fields.length === 0 ? onlyId : undeclared);
  harden(Row);
  weakSet(byAbsent, absent, Row);
  return Row;
}

function idGetter(this: Base): bigint {
  return recordId(this);
}

/** The id of `record`, from its frame (never from a property module code could shadow). */
function recordId(record: Base): bigint {
  const ids = frameOf(record).cols["id"] as BigInt64Array | undefined;
  if (ids === undefined) throw fail(CODE_READ, "this record has no id yet (it is being created)");
  return ids[rowOf(record)] ?? 0n;
}

/**
 * The context of defaults, checks and actions; computes get none (decisions 2.1). The fallbacks read the hosts that
 * send fewer keys: one sending only the whole list (no `companiesCount`) as the list with its length and no next
 * page, and one sending none of the three (zn-runtime's own calls) as `[]`, 0 and no next page, as before. The
 * first may go once the server half of #325 lands; the second stays.
 */
function callCtx(params: Params): Record<string, unknown> {
  const given = (params as { readonly companies?: readonly string[] | null }).companies;
  const companies = given === undefined ? NONE : given;
  const count = (params as { readonly companiesCount?: number }).companiesCount ?? (companies === null ? 0 : companies.length);
  const next = (params as { readonly companiesNext?: string | null }).companiesNext ?? null;
  return { now: params.now, today: params.today, tz: params.tz, user: params.user, company: params.company, companies, companiesCount: count, companiesNext: next };
}

// ── Values out ──

/** Values a compute or default returns, as the column of `col`'s kind. */
function columnOf(name: string, col: Col, values: readonly unknown[]): ColumnsResult {
  const n = values.length;
  const bits = new Uint8ArrayOf((n + 7) >> 3);
  let nulls = false;
  const mark = (i: number): void => {
    bits[i >> 3] = (bits[i >> 3] ?? 0) | (1 << (i & 7));
  };
  const typed = <T extends BigInt64Array | Int32Array | Float64Array | Uint8Array>(out: T, put: (v: unknown, i: number) => void): ColumnsResult => {
    for (let i = 0; i < n; i += 1) {
      const v = values[i];
      if (v === null || v === undefined) nulls = true;
      else {
        put(v, i);
        mark(i);
      }
    }
    return nulls ? { cols: { [name]: out }, valid: { [name]: bits } } : { cols: { [name]: out } };
  };
  switch (col.k) {
    case "int":
    case "ref": {
      const out = new BigInt64ArrayOf(n);
      return typed(out, (v, i) => {
        const whole = idOf(v, name);
        // The array would keep the low 64 bits.
        if (whole > MAX_INT || whole < MIN_INT) throw new TypeErrorOf(`${name}: the value is outside the 64-bit whole numbers an int holds`);
        out[i] = whole;
      });
    }
    case "bool": {
      const out = new Uint8ArrayOf(n);
      return typed(out, (v, i) => {
        if (typeof v !== "boolean") throw new TypeErrorOf(`${name}: expected true or false, got ${typeof v}`);
        out[i] = v ? 1 : 0;
      });
    }
    case "date": {
      const out = new Int32ArrayOf(n);
      return typed(out, (v, i) => {
        if (typeof v !== "number" || !isInteger(v)) throw new TypeErrorOf(`${name}: expected days since 1970-01-01, a whole number`);
        if (v > MAX_DAY || v < MIN_DAY) throw new TypeErrorOf(`${name}: the value is outside the days a date holds`);
        out[i] = v;
      });
    }
    case "datetime": {
      const out = new Float64ArrayOf(n);
      return typed(out, (v, i) => {
        if (typeof v !== "number") throw new TypeErrorOf(`${name}: expected epoch milliseconds, got ${typeof v}`);
        out[i] = v;
      });
    }
    case "json": {
      const out: (string | null)[] = new ArrayOf<string | null>(n);
      for (let i = 0; i < n; i += 1) {
        const v = values[i];
        // Plain data only, as in an action's write: a promise or a record would be stored as `{}`.
        out[i] = v === null || v === undefined ? null : stringify(plainJson(v, name, (why) => { throw new TypeErrorOf(why); }, new SetOf<object>(), 1, MAX_JSON_DEPTH));
      }
      return { cols: { [name]: out } };
    }
    case "ref_many":
    case "children":
      throw new TypeErrorOf(`${name}: a ${col.k} field cannot be computed`);
    default: {
      const out: (string | null)[] = new ArrayOf<string | null>(n);
      for (let i = 0; i < n; i += 1) {
        const v = values[i];
        if (v === null || v === undefined) out[i] = null;
        else if (typeof v !== "string") throw new TypeErrorOf(`${name}: expected a string, got ${typeof v}`);
        else out[i] = v;
      }
      return { cols: { [name]: out } };
    }
  }
}

/** An id from a record, a bigint, a safe integer or its decimal text. */
function idOf(v: unknown, name: string): bigint {
  if (typeof v === "bigint") return v;
  if (typeof v === "number" && isSafeInteger(v)) return BigIntOf(v);
  if (typeof v === "string" && exec(DIGITS, v) !== null) return BigIntOf(v);
  if (typeof v === "object" && v !== null && "id" in v) return idOf((v as { id: unknown }).id, name);
  throw new TypeErrorOf(`${name}: expected a record or an id, got ${typeof v}`);
}

// ── Computes, defaults, formulas ──

/** `computes.<field>.get` over the batch. */
export function compute(get: (row: unknown) => unknown, name: string, out: Col, shape: Shape, batch: Batch, absent?: readonly string[]): ColumnsResult {
  const Row = rowClass(shape, absent);
  const values: unknown[] = new ArrayOf<unknown>(batch.length);
  for (let i = 0; i < batch.length; i += 1) values[i] = get(new Row(batch, i));
  return columnOf(name, out, values);
}

/** `defaults.<field>.get`, once per new record. */
export function defaults(get: (ctx: unknown) => unknown, name: string, out: Col, batch: Batch, params: Params): ColumnsResult {
  const ctx = freeze(callCtx(params));
  const values: unknown[] = new ArrayOf<unknown>(batch.length);
  for (let i = 0; i < batch.length; i += 1) values[i] = get(ctx);
  return columnOf(name, out, values);
}

/**
 * A formula over the batch, with no module code (`formula.ts`): compiled once (`compileFormula`, kept per
 * formula like the record class per shape), never for a batch without rows.
 */
export function formula(ast: FormulaJson, name: string, out: Col, shape: Shape, batch: Batch, dec: Decimal, money?: FormulaMoney): ColumnsResult {
  const values: (string | null)[] = new ArrayOf<string | null>(batch.length);
  if (batch.length > 0) {
    const Row = rowClass(shape);
    const run = compiled(ast, dec, money);
    for (let i = 0; i < batch.length; i += 1) values[i] = run(new Row(batch, i) as unknown as Record<string, unknown>);
  }
  return columnOf(name, out, values);
}

/** The value of `ast` for one record (`compileFormula` for a single use). */
export function evaluate(ast: FormulaJson, row: Record<string, unknown>, dec: Decimal, money?: FormulaMoney): string | null {
  return compileFormula(ast, dec, money)(row);
}

function decimalOf(v: unknown): Operand {
  if (v === null || v === undefined) return null;
  if (typeof v === "string") return v;
  if (typeof v === "bigint") return { units: v, scale: 0 };
  throw new TypeErrorOf(`a formula operand is ${typeof v}, not a number`);
}

// ── Checks ──

/** `checks.<name>.test` over the batch: `false` fails with `message`, a string fails with that text. */
export function check(test: (row: unknown, ctx: unknown) => unknown, message: string, field: string | undefined, shape: Shape, batch: Batch, params: Params, absent?: readonly string[]): Violation[] {
  const Row = rowClass(shape, absent);
  const ctx = freeze(callCtx(params));
  const out: Violation[] = [];
  for (let i = 0; i < batch.length; i += 1) {
    const result = test(new Row(batch, i), ctx);
    if (result === true) continue;
    const text = typeof result === "string" ? result : message;
    if (result !== false && typeof result !== "string") throw new TypeErrorOf(`a check returned ${typeof result}: return true, false or a message`);
    push(out, field === undefined ? { row: i, message: text } : { row: i, field, message: text });
  }
  return out;
}

/** `checks.<name>.batch`: the failing rows, by record or index. */
export function checkBatch(run: (rows: readonly unknown[], ctx: unknown) => unknown, message: string, field: string | undefined, shape: Shape, batch: Batch, params: Params, absent?: readonly string[]): Violation[] {
  const Row = rowClass(shape, absent);
  const rows: Base[] = [];
  for (let i = 0; i < batch.length; i += 1) push(rows, new Row(batch, i));
  const failures = run(freeze(rows), freeze(callCtx(params)));
  if (!isArray(failures)) throw new TypeErrorOf("a batch check returns a list of failures");
  const list = failures as { row?: unknown; message?: unknown; field?: unknown }[];
  const out: Violation[] = [];
  for (let i = 0; i < list.length; i += 1) {
    const f = list[i] ?? {};
    const row = typeof f.row === "number" ? f.row : positionOf(rows, f.row);
    if (!isInteger(row) || row < 0 || row >= batch.length) throw new TypeErrorOf("a batch check failure names a row outside the batch");
    const text = typeof f.message === "string" ? f.message : message;
    const at = typeof f.field === "string" ? f.field : field;
    push(out, at === undefined ? { row, message: text } : { row, field: at, message: text });
  }
  return out;
}

// ── Actions ──

/** A record this run creates: an earlier `create` op of the write set, by its label. */
interface CreatedHandle {
  readonly model: string;
  readonly tmp: string;
}

/**
 * A created record's handle and the run that created it (its recorder's `run` token, never the recorder:
 * a handle module code keeps must not keep a past run's write set alive).
 */
interface CreatedEntry {
  readonly run: object;
  readonly handle: CreatedHandle;
}

/**
 * Every object that stands for a record a run created, to its entry: the handle itself (`ctx.create`,
 * `children.add`) and the row `children.add` puts in the list. Kept out of the objects' own keys, so a
 * field named `model` or `tmp` reads as the field and a plain object with those keys is no handle; the
 * run is kept with it because every run numbers its labels from `new1`, so a handle kept from one run
 * would otherwise name another run's record.
 */
const createdOf = new WeakMapOf<object, CreatedEntry>();

/** What one action call records. */
class Recorder {
  readonly ops: WriteOp[] = [];
  readonly messages: string[] = [];
  /** `params.companiesNext` when the run asked for the next page of companies (`ctx.moreCompanies()`). */
  companiesNext: string | undefined = undefined;
  /** This run, as `createdOf` names it. */
  readonly run: object = freeze({ __proto__: null });
  private labels = 0;
  /** Index of the update op a change to each batch record joins, by id: its last one (`joins`). */
  private readonly updates = new MapOf<string, number>();
  /** Index of the create op of each record this run made, by its label. */
  private readonly creates = new MapOf<string, number>();
  /** Index of the last create, update or delete op: a mail is composed after the commit, so it orders nothing. */
  private lastWrite = -1;
  /** Index of the last delete op: what a delete may do is checked when it runs, by what its record holds then. */
  private lastDelete = -1;
  /** The records this run deleted, by model. */
  private readonly deleted = new MapOf<string, Gone>();
  /** The fields of the action's model that are part of a unique key (the glue's `unique`). */
  private readonly unique: ReadonlySet<string>;

  readonly model: string;
  /** The action's `writes`, when it declares them: the only fields of its records it may set. */
  private readonly writes: ReadonlySet<string> | undefined;
  /** The action's `sends`: the only mails `ctx.after.mail` may send. */
  private readonly sends: ReadonlySet<string> | undefined;
  /** The glue's lists of `writes` and `sends` as given, for the error texts. */
  private readonly writesList: readonly string[];
  private readonly sendsList: readonly string[];
  /** The action's targets (`["current"]` when it declares none): the only ones `ctx.open` may name, and their list for the error texts. */
  private readonly targets: ReadonlySet<string>;
  private readonly targetsList: readonly string[];
  /** The screen `ctx.open` named, once it did. */
  private opened: OpenJson | undefined = undefined;

  constructor(model: string, options: ActionOptions | undefined) {
    const writes = optionList(options, "writes");
    const sends = optionList(options, "sends");
    const targets = optionList(options, "targets") ?? DEFAULT_TARGETS;
    this.unique = setOf(optionList(options, "unique") ?? NONE);
    this.model = model;
    this.writes = writes === undefined ? undefined : setOf(writes);
    this.sends = sends === undefined ? undefined : setOf(sends);
    this.writesList = writes ?? NONE;
    this.sendsList = sends ?? NONE;
    this.targets = setOf(targets);
    this.targetsList = targets;
  }

  /** Refuses a change to field `name` of the batch's records that the action's `writes` leaves out. */
  allow(name: string): void {
    if (this.writes !== undefined && !setHas(this.writes, name)) {
      throw fail(CODE_WRITE, `${name} is changed but not declared in the action's writes (${listText(this.writesList)})`);
    }
  }

  /** Records `name = value` on batch record `id`; `links`: the field is a `ref` or `ref_many`, so `value` may hold labels. */
  update(id: bigint, name: string, value: unknown, links: boolean): void {
    this.allow(name);
    const key = StringOf(id);
    let at = mapGet(this.updates, key);
    if (at === undefined || !this.joins(at, name, value, links)) {
      at = this.write({ op: "update", model: this.model, id: key, values: {} });
      mapSet(this.updates, key, at);
    }
    put((this.ops[at] as { values: Record<string, unknown> }).values, name, value);
  }

  create(model: string, values: Record<string, unknown>): CreatedHandle {
    this.labels += 1;
    const tmp = `new${StringOf(this.labels)}`;
    mapSet(this.creates, tmp, this.write({ op: "create", model, tmp, values }));
    const handle: CreatedHandle = freeze({ model, tmp });
    weakSet(createdOf, handle, { run: this.run, handle });
    return handle;
  }

  /** A `delete` op of record `id` of `model`: a stored one's id, or a created one's label. */
  remove(model: string, id: bigint | { readonly tmp: string }): void {
    this.lastDelete = this.write({ op: "delete", model, id: typeof id === "bigint" ? StringOf(id) : id });
    let gone = mapGet(this.deleted, model);
    if (gone === undefined) {
      gone = { ids: new SetOf<bigint>(), labels: new SetOf<string>(), count: 0 };
      mapSet(this.deleted, model, gone);
    }
    if (typeof id === "bigint") setAdd(gone.ids, id);
    else setAdd(gone.labels, id.tmp);
    gone.count += 1;
  }

  /** `ctx.after.mail(id, record, options)`: a `send_mail` op, checked as the server checks it (ZN-M108). */
  sendMail(id: unknown, record: unknown, options: unknown): void {
    const bad = (why: string): never => {
      throw fail(CODE_MAIL, `ctx.after.mail: ${why}`);
    };
    if (typeof id !== "string") return bad("give the mail id as a string, e.g. \"sales:quote_sent\"");
    if (this.sends === undefined || !setHas(this.sends, id)) return bad(`${id} is not in the action's sends (${listText(this.sendsList)})`);
    const target = this.recordRef(record, bad);
    // The mail's own model is the host's to check; a record that says nothing of its model is refused here.
    this.recordModel(record, undefined, "give its id if the mail is about it: ctx.after.mail(id, record.id)", bad);
    const op: { op: "send_mail"; mail: string; record: unknown; to?: string[]; cc?: string[]; bcc?: string[]; key?: string; at?: number } = { op: "send_mail", mail: id, record: target };
    if (options !== undefined) {
      if (typeof options !== "object" || options === null || isArray(options)) return bad("options is an object: { to?, cc?, bcc?, key?, at? }");
      let extra = 0;
      const given = entries(options);
      for (let i = 0; i < given.length; i += 1) {
        // By index, never destructured or iterated (`rowClass`).
        const pair = given[i];
        const key = pair?.[0] ?? "";
        const value = pair?.[1];
        if (key === "to" || key === "cc" || key === "bcc") {
          if (!isArray(value)) return bad(`${key} is a list of mail addresses`);
          const list: string[] = [];
          for (let j = 0; j < value.length; j += 1) {
            const a: unknown = value[j];
            if (typeof a !== "string" || !isAddress(a)) return bad(`${key} is a list of mail addresses`);
            push(list, a);
          }
          extra += list.length;
          // Defined, never assigned: a setter module code put on Object.prototype would take the list.
          put(op as Record<string, unknown>, key, list);
        } else if (key === "key") {
          if (typeof value !== "string" || !isMailKey(value)) return bad(`key must be 1 to ${MAX_MAIL_KEY} visible characters, with no space or control character`);
          put(op as Record<string, unknown>, "key", value);
        } else if (key === "at") {
          if (typeof value !== "number" || !isSafeInteger(value) || value < 0) return bad("at is epoch milliseconds, a non-negative safe integer");
          put(op as Record<string, unknown>, "at", value);
        } else {
          return bad(`unknown option ${stringify(key)}: use to, cc, bcc, key or at`);
        }
      }
      if (extra > MAX_MAIL_EXTRA) return bad(`${extra} extra addresses, over the ${MAX_MAIL_EXTRA} one send may add`);
    }
    push(this.ops, op as WriteOp);
  }

  result(): WriteSet {
    const set: WriteSet = this.messages.length === 0 ? { ops: this.ops } : { ops: this.ops, messages: this.messages };
    const paged = this.companiesNext === undefined ? set : { ...set, companiesNext: this.companiesNext };
    return this.opened === undefined ? paged : { ...paged, open: this.opened };
  }

  // ── The screen an action opens (decisions 2.2, 4.5) | #919 ──

  /**
   * The id a write set holds for `record`, a record of the batch, one this run created (`{ tmp }`) or an id
   * (bigint); `bad` for anything else (`ctx.after.mail`, `ctx.open`, `ctx.delete`).
   */
  private recordRef(record: unknown, bad: (why: string) => never): unknown {
    let target: unknown;
    if (typeof record === "bigint") target = encode(record, undefined, "record", this);
    else if (typeof record === "object" && record !== null) {
      const entry = createdEntry(record);
      if (entry !== undefined) {
        if (entry.run !== this.run) return bad(`the created record ${entry.handle.tmp} is not part of this run`);
        target = { tmp: entry.handle.tmp };
      } else if ("id" in record) {
        // Read once: a getter in module code could answer the check with a bigint and the encode with another value.
        const recordId: unknown = (record as { id: unknown }).id;
        if (typeof recordId === "bigint") target = encode(recordId, undefined, "record", this);
      }
    }
    return target === undefined ? bad("the record is a record of the batch, one this run created, or an id (bigint)") : target;
  }

  /**
   * `ctx.open(where)`: the write set's `open`, checked here as far as the run knows (ZN-L633: a second call, a
   * blank name, a target the action does not declare, a record with a filter, a filter that is not JSON data); the host checks
   * the rest (ZN-L630 to ZN-L632). Each key is read once, so what is checked is what is written.
   */
  open(where: unknown): void {
    const bad = (why: string): never => {
      throw fail(CODE_OPEN, `ctx.open: ${why}`);
    };
    if (this.opened !== undefined) return bad("a run opens one screen, and this one already did (a run over several records opens one: open it from batch)");
    if (typeof where !== "object" || where === null || isArray(where)) return bad("give an object: { model?, record? or filter?, view?, target? }");
    let model: string | undefined;
    let view: string | undefined;
    let target: string | undefined;
    let record: unknown;
    let filter: unknown;
    const given = entries(where);
    for (let i = 0; i < given.length; i += 1) {
      // By index, never destructured or iterated (`rowClass`); a key left undefined counts as left out.
      const pair = given[i];
      const key = pair?.[0] ?? "";
      const value: unknown = pair?.[1];
      if (value === undefined) continue;
      if (key === "record") record = value;
      else if (key === "filter") filter = value;
      else if (key === "model" || key === "view" || key === "target") {
        if (typeof value !== "string") return bad(`${key} is a string`);
        if (exec(BLANK, value) !== null) return bad(`${key} is blank: give its name, or leave the key out`);
        if (key === "model") model = value;
        else if (key === "view") view = value;
        else target = value;
      } else return bad(`unknown key ${stringify(key)}: use model, record, filter, view or target`);
    }
    if (target !== undefined && !setHas(this.targets, target)) return bad(`target ${stringify(target)} is not one of the action's targets (${listText(this.targetsList)})`);
    if (record !== undefined && filter !== undefined) return bad("give a record or a filter, not both");
    const out: Record<string, unknown> = {};
    if (record !== undefined) {
      const id = this.recordRef(record, bad);
      put(out, "model", this.recordModel(record, model, "name its model: { model, record } (a related record or a child row opens under its own model, never the action's)", bad));
      put(out, "id", id);
    } else {
      put(out, "model", model ?? this.model);
    }
    if (filter !== undefined) {
      if (typeof filter !== "object" || filter === null) return bad("filter is the filter JSON: an object, or a [path, op, value] list");
      put(out, "filter", plainJson(filter, "filter", bad, new SetOf<object>(), 1, MAX_OPEN_FILTER_DEPTH));
    }
    if (view !== undefined) put(out, "view", view);
    if (target !== undefined) put(out, "target", target);
    this.opened = out as OpenJson;
  }

  /**
   * The model of `record` (already checked by `recordRef`), `model` the one the call named: a record this run
   * created is of its own model and a record of this run's batch of the action's, which a named model must equal;
   * an id is of the named model or the action's. Any other record (a related record, a child row, a batch record
   * of another run, an `{ id }` object) says nothing of its model, so it needs one named: `fix` says how.
   */
  private recordModel(record: unknown, model: string | undefined, fix: string, bad: (why: string) => never): string {
    if (typeof record === "bigint") return model ?? this.model;
    const created = createdEntry(record);
    if (created !== undefined) {
      if (model !== undefined && model !== created.handle.model) return bad(`the created record ${created.handle.tmp} is a ${created.handle.model}, not ${modelText(model)}`);
      return created.handle.model;
    }
    if (draftRecorder(record) === this) {
      if (model !== undefined && model !== this.model) return bad(`a record of the batch is a ${this.model}, not ${modelText(model)}`);
      return this.model;
    }
    return model ?? bad(`the record is not one of the batch or one this run created, so ${fix}`);
  }

  // ── What a delete names, and the order of the writes | #977, #980 ──

  /**
   * `ctx.delete(record)` for a record of the batch or one this run created, `ctx.delete(model, record)` for any
   * other: a related record or a child row holds only an id, which under the action's model names another record.
   */
  delete(first: unknown, second: unknown): void {
    const bad = (why: string): never => {
      throw fail(CODE_WRITE, `ctx.delete: ${why}`);
    };
    const named = typeof first === "string" ? first : undefined;
    if (named === undefined && second !== undefined) return bad("give a record, or a model id and a record");
    const record = named === undefined ? first : second;
    const id = this.recordRef(record, bad);
    const fix = "name its model: ctx.delete(model, record)";
    // An id alone would be taken for the action's model, as `ctx.open` takes it: a delete asks for the model.
    if (named === undefined && typeof record === "bigint") return bad(`the record is not one of the batch or one this run created, so ${fix}`);
    this.remove(this.recordModel(record, named, fix, bad), typeof id === "object" ? (id as { readonly tmp: string }) : BigIntOf(id as number | string));
  }

  /** Appends a create, update or delete op and returns its index. */
  private write(op: WriteOp): number {
    const at = this.ops.length;
    push(this.ops, op);
    this.lastWrite = at;
    return at;
  }

  /**
   * Whether a change joins the record's update op at `at`, which saves a statement, instead of starting a new one.
   * It joins unless that would move it in front of a write made since that it depends on or that depends on it: a
   * delete came since (a rule may check it by this record), the value holds a record created since (its label is not
   * declared yet at `at`), the op holds another value of the field (it would be lost), or the field is part of a
   * unique key (two records may trade a value). The value the op holds already changes nothing, so it always joins;
   * a `ref_many` list replaces the one the op holds, since links are written apart and a loop adding one link at a
   * time would else write each list again for every link.
   */
  private joins(at: number, name: string, value: unknown, links: boolean): boolean {
    if (this.lastWrite <= at) return true;
    const held = (this.ops[at] as { values: Record<string, unknown> }).values;
    const holds = hasOwn(held, name);
    if (holds && (typeof value !== "object" || value === null) && held[name] === value) return true;
    if (this.lastDelete > at || setHas(this.unique, name) || (links && this.lastLabel(value) > at)) return false;
    return !holds || (links && isArray(value));
  }

  /** What this run deleted of `model`, `undefined` while it deleted none: a list then needs no filter. */
  goneOf(model: string): Gone | undefined {
    return mapGet(this.deleted, model);
  }

  /** Index of the last create op whose label `value`, an encoded `ref` or `ref_many`, holds; -1 for none. */
  private lastLabel(value: unknown): number {
    if (typeof value !== "object" || value === null) return -1;
    if (!isArray(value)) return mapGet(this.creates, (value as { readonly tmp: string }).tmp) ?? -1;
    let last = -1;
    for (let i = 0; i < value.length; i += 1) {
      const at = this.lastLabel(value[i]);
      if (at > last) last = at;
    }
    return last;
  }
}

/** Most extra addresses one `send_mail` op adds, `to`, `cc` and `bcc` together (zn-runtime `MAX_MAIL_EXTRA`). */
export const MAX_MAIL_EXTRA = 50;
/** Longest idempotency key of a `send_mail` op, in characters (zn-runtime `MAX_MAIL_KEY`). */
export const MAX_MAIL_KEY = 200;
/** Longest address, in bytes (zn-runtime `MAX_ADDRESS`). */
export const MAX_ADDRESS = 254;

/** A `send_mail` key as zn-runtime accepts it: visible characters only (no control, format or white space character). */
export function isMailKey(s: string): boolean {
  return s !== "" && codePoints(s) <= MAX_MAIL_KEY && exec(NOT_IN_KEY, s) === null;
}

/** A plausible mail address, as zn-runtime's `is_address` accepts it. */
export function isAddress(s: string): boolean {
  const at = indexOf(s, "@");
  if (at < 0) return false;
  const local = slice(s, 0, at);
  const domain = slice(s, at + 1);
  const plain = (part: string): boolean => part !== "" && exec(NOT_IN_ADDRESS, part) === null;
  return utf8Length(s) <= MAX_ADDRESS && plain(local) && plain(domain) && indexOf(domain, ".") >= 0 && domain[0] !== "." && domain[domain.length - 1] !== "." && indexOf(domain, "..") < 0;
}

/** Not in a mail key: a control, format or white space character. */
const NOT_IN_KEY = /[\p{Cc}\p{Cf}\s]/u;
/** Not in either part of an address: a control, format or white space character, a lone surrogate, or a special a header would need quoted. */
const NOT_IN_ADDRESS = /[\p{Cc}\p{Cf}\p{Cs}\s<>"@,;:()[\]\\]/u;

/** UTF-8 length of `s` in bytes (the logic engine has no TextEncoder), read by index: a lone surrogate counts 3, as its code point. */
function utf8Length(s: string): number {
  let n = 0;
  for (let i = 0; i < s.length; i += 1) {
    const c = charCodeAt(s, i);
    if (c >= 0xd800 && c <= 0xdbff && i + 1 < s.length && charCodeAt(s, i + 1) >= 0xdc00 && charCodeAt(s, i + 1) <= 0xdfff) {
      n += 4;
      i += 1;
    } else {
      n += c < 0x80 ? 1 : c < 0x800 ? 2 : 3;
    }
  }
  return n;
}

/**
 * A value as a write set holds it (decisions 2.1, the "In JSON" column). A record is told by what it is (a record of
 * a batch, a related record's handle, one this run created), never by an `id` key. Without `col` (a create of
 * another model, whose field kinds the glue does not know) any other object is json, and so is an item of a list
 * that is no record or id. Json is copied (`plainJson`), so what a record inside it stands for is never lost and a
 * later change to the object does not reach the op.
 */
function encode(v: unknown, col: Col | undefined, name: string, rec: Recorder): unknown {
  if (v === undefined) throw fail(CODE_WRITE, `${name} was given undefined; write null to clear it`);
  if (v === null) return null;
  if (col?.k === "json") return jsonValue(v, name, new SetOf<object>(), 1);
  if (col?.k === "ref_many") {
    if (!isArray(v)) throw fail(CODE_WRITE, `${name} is a list of records`);
    const list = v as unknown[];
    const out: unknown[] = [];
    for (let i = 0; i < list.length; i += 1) push(out, encode(list[i], REF, name, rec));
    return out;
  }
  if (typeof v === "bigint") return isSafeInteger(NumberOf(v)) ? NumberOf(v) : StringOf(v);
  if (col?.k === "ref" && typeof v !== "object") idScalar(v, name);
  if (typeof v === "object") {
    const handle = createdHandle(v, rec);
    if (handle !== undefined) return { tmp: handle.tmp };
    const id = storedId(v);
    if (id !== undefined) return encode(id, undefined, name, rec);
    if (col !== undefined) throw fail(CODE_WRITE, `${name} was given an object; give a value, a record or an id`);
    const onPath = new SetOf<object>();
    if (!isArray(v)) return jsonValue(v, name, onPath, 1);
    const list: readonly unknown[] = v;
    const out: unknown[] = [];
    setAdd(onPath, list);
    for (let i = 0; i < list.length; i += 1) {
      const item = list[i];
      const plain = typeof item === "object" && item !== null && createdHandle(item, rec) === undefined && storedId(item) === undefined;
      push(out, plain ? jsonValue(item, `${name}/${StringOf(i)}`, onPath, 2) : encode(item, undefined, name, rec));
    }
    return out;
  }
  return v;
}

/**
 * Field values as a write set holds them; `raw` takes them as given. `kinds` holds the kinds known of some fields of
 * another model (what `uses` declares of a list's rows), so a wrong value is refused here, by its field's name.
 */
function values(input: unknown, kinds: Shape | undefined, what: string, rec: Recorder, raw?: Record<string, unknown>): Record<string, unknown> {
  if (typeof input !== "object" || input === null) throw fail(CODE_WRITE, `${what} takes an object of field values`);
  noRecord(input, what);
  const out: Record<string, unknown> = {};
  const given = entries(input);
  for (let i = 0; i < given.length; i += 1) {
    const pair = given[i];
    const name = pair?.[0] ?? "";
    const col = kinds !== undefined && hasOwn(kinds, name) ? kinds[name] : undefined;
    // Defined, never assigned: a key named `__proto__` stays a key, and no setter on Object.prototype runs.
    put(out, name, encode(pair?.[1], col, name, rec));
    if (raw !== undefined) put(raw, name, pair?.[1]);
  }
  return out;
}

type DraftClass = new (frame: Frame, i: number, rec: Recorder) => DraftBase;
const drafts = new WeakMapOf<Shape, WeakMap<Shape, DraftClass>>();

/**
 * The record class of an action: getters over `reads` (the loaded paths), setters for every writable
 * field of `fields` (the model's own), recording into the run's write set.
 */
function draftClass(reads: Shape, fields: Shape): DraftClass {
  let byFields = weakGet(drafts, reads);
  if (byFields === undefined) {
    byFields = new WeakMapOf();
    weakSet(drafts, reads, byFields);
  }
  const found = weakGet(byFields, fields);
  if (found !== undefined) return found;
  const Draft: DraftClass = class extends DraftBase {
    // Written out, as in `rowClass`.
    constructor(frame: Frame, i: number, rec: Recorder) {
      super(frame, i, rec);
      freeze(this);
    }
  };
  const proto = Draft.prototype as object;
  defineProperty(proto, "id", { __proto__: null, get: idGetter });
  // Shapes are walked by index, never iterated (`rowClass`).
  const own = entries(fields);
  for (let at = 0; at < own.length; at += 1) {
    const field = own[at];
    const name = field?.[0] ?? "";
    const col: Col = field?.[1] ?? { k: "string" };
    const loaded = hasOwn(reads, name) ? reads[name] : undefined;
    const base = loaded === undefined ? undefined : getter(name, loaded);
    if (col.k === "file") {
      const why = `${name} is a file, which logic never receives`;
      defineProperty(proto, name, {
        __proto__: null,
        get() {
          throw fail(CODE_READ, why);
        },
        set() {
          throw fail(CODE_WRITE, why);
        },
      });
      continue;
    }
    if (col.k === "children" || col.k === "ref_many") {
      const many = col.k === "ref_many";
      defineProperty(proto, name, {
        __proto__: null,
        get(this: DraftBase) {
          const rows = base === undefined ? [] : (reflectApply(base, this, []) as readonly unknown[]);
          const list = many ? refList(this, name, col, rows, loaded) : childList(this, name, col, rows, loaded);
          // `set()` gives a `ref_many` its whole list, so from then on it reads without `uses`.
          return base === undefined && !(many && hasOwn(writtenOf(this), name)) ? unloaded(list, name) : list;
        },
        set() {
          throw fail(CODE_WRITE, `${name} is a ${col.k} field: change it with ${col.k === "children" ? ".add() and .remove()" : ".add(), .remove() and .set()"}`);
        },
      });
      continue;
    }
    defineProperty(proto, name, {
      __proto__: null,
      get(this: DraftBase) {
        const own = writtenOf(this);
        // Json reads as a fresh copy, as a loaded value does: changing it changes nothing until it is assigned.
        if (hasOwn(own, name)) {
          if (col.k === "json") return jsonValue(own[name], name, new SetOf<object>(), 1);
          if (col.k !== "ref") return own[name];
          // A reference reads as a record, whatever form it was given in: made on the first read, then the same one.
          const record = readRef(own[name], base === undefined ? null : reflectApply(base, this, []));
          put(own, name, record);
          return record;
        }
        if (base === undefined) throw fail(CODE_READ, `${name} is read but not declared in uses`);
        return reflectApply(base, this, []);
      },
      set(this: DraftBase, value: unknown) {
        if (!writable(col)) throw fail(CODE_WRITE, `${name} is computed`);
        const rec = recorderOf(this);
        const json = encode(value, col, name, rec);
        // Recorded first: a change that is refused is not read back.
        rec.update(recordId(this), name, json, col.k === "ref");
        put(writtenOf(this), name, col.k === "json" ? json : value);
      },
    });
  }
  const loads = entries(reads);
  for (let at = 0; at < loads.length; at += 1) {
    const field = loads[at];
    const name = field?.[0] ?? "";
    if (!hasOwn(fields, name)) defineProperty(proto, name, { __proto__: null, get: getter(name, field?.[1] ?? { k: "string" }) });
  }
  defineProperty(proto, "set", {
    __proto__: null,
    value(this: Record<string, unknown>, input: unknown) {
      if (typeof input !== "object" || input === null) throw fail(CODE_WRITE, "set() takes an object of field values");
      noRecord(input, "set()");
      const given = entries(input);
      for (let i = 0; i < given.length; i += 1) {
        const pair = given[i];
        const name = pair?.[0] ?? "";
        if (!hasOwn(fields, name)) throw fail(CODE_WRITE, `set(): ${name} is not a field of the model`);
        if (fields[name]?.k === "ref_many") (this[name] as { set(rows: unknown): void }).set(pair?.[1]);
        else this[name] = pair?.[1];
      }
    },
  });
  refuseSystem(proto, reads);
  harden(Draft);
  weakSet(byFields, fields, Draft);
  return Draft;
}

/**
 * A draft's `children` list: the loaded rows, then those `add` gave (each a record of this run, reading what it was
 * given of the fields `uses` declares: `createdClass`; `add` returns the handle), less those the run deleted, here or
 * with `ctx.delete`. Each read is a fresh frozen list. `remove` takes a row of this list only, and ignores a deleted one.
 */
function childList(parent: DraftBase, name: string, col: Col, rows: readonly unknown[], loaded: Col | undefined): readonly unknown[] {
  const key = `\u0000${name}`;
  const own = writtenOf(parent);
  const rec = recorderOf(parent);
  const state = hasOwn(own, key) ? (own[key] as ChildState) : { added: [], left: rows, seen: 0 };
  put(own, key, state);
  const added = state.added;
  const target = hasOwn(col, "t") ? (col.t ?? "") : "";
  const gone = rec.goneOf(target);
  // Filtered again only after another delete, from what the last one left.
  if (gone !== undefined && gone.count !== state.seen) {
    state.left = without(state.left, gone);
    state.seen = gone.count;
  }
  const list = copyOf(state.left);
  for (let i = 0; i < added.length; i += 1) if (!isGone(gone, added[i])) push(list, added[i]);
  const inverse = hasOwn(col, "inv") ? (col.inv ?? "") : "";
  defineProperty(list, "add", {
    __proto__: null,
    value(input: unknown) {
      const raw: Record<string, unknown> = {};
      const kinds = loaded !== undefined && hasOwn(loaded, "s") ? loaded.s : undefined;
      const given = values(input, kinds, `${name}.add()`, rec, raw);
      if (hasOwn(given, inverse)) throw fail(CODE_WRITE, `${name}.add(): ${inverse} is set by the parent`);
      rec.allow(name);
      put(given, inverse, encode(recordId(parent), undefined, inverse, rec));
      // Read back before the create is recorded: a refusal the action catches leaves no op.
      const own: Record<string, unknown> = {};
      const shape = kinds === undefined ? [] : entries(kinds);
      for (let i = 0; i < shape.length; i += 1) {
        const field = shape[i];
        const at = field?.[0] ?? "";
        if (at === inverse) put(own, at, parent);
        else if (hasOwn(raw, at)) put(own, at, readBack(raw[at], given[at], field?.[1]));
      }
      const created = rec.create(target, given);
      push(added, createdRow({ run: rec.run, handle: created }, new (createdClass(loaded))(own)));
      return created;
    },
  });
  defineProperty(list, "remove", {
    __proto__: null,
    value(row: unknown) {
      rec.allow(name);
      const notMine = (): Error => fail(CODE_WRITE, `${name}.remove(): the record is not one of this list; delete another record with ctx.delete(model, record)`);
      const handle = createdHandle(row, rec);
      if (handle !== undefined) {
        let mine = false;
        for (let i = 0; i < added.length && !mine; i += 1) mine = createdEntry(added[i])?.handle === handle;
        if (!mine) throw notMine();
        if (!isGone(rec.goneOf(target), handle)) rec.remove(target, { tmp: handle.tmp });
        return;
      }
      if (loaded === undefined) throw fail(CODE_READ, `${name} is changed by remove but not declared in uses`);
      if (!isRowOf(row, rows)) throw notMine();
      if (!isGone(rec.goneOf(target), row)) rec.remove(target, recordId(row));
    },
  });
  return freeze(list);
}

/**
 * A draft's `ref_many` list: the loaded rows (`loaded`, the field as `uses` declares it), or what the run wrote once
 * it did (`linkedRows`), less those it deleted. Each read is a fresh frozen list.
 */
function refList(parent: DraftBase, name: string, col: Col, rows: readonly unknown[], loaded: Col | undefined): readonly unknown[] {
  const own = writtenOf(parent);
  const rec = recorderOf(parent);
  const target = hasOwn(col, "t") ? (col.t ?? "") : "";
  const now = (): unknown[] => {
    const from = hasOwn(own, name) ? (own[name] as readonly unknown[]) : rows;
    const gone = rec.goneOf(target);
    return gone === undefined ? copyOf(from) : without(from, gone);
  };
  const list = now();
  const current = (): unknown[] => {
    if (loaded === undefined && !hasOwn(own, name)) throw fail(CODE_READ, `${name} is changed by add/remove but not declared in uses`);
    return now();
  };
  const write = (next: unknown[]): void => {
    // Recorded first, as in a field's setter.
    rec.update(recordId(parent), name, encode(next, col, name, rec), true);
    put(own, name, linkedRows(next, rows));
  };
  /** One text per record: a created one's label (`new1`), else the id, which no label equals. */
  const key = (v: unknown): string => {
    const handle = createdHandle(v, rec);
    if (handle !== undefined) return handle.tmp;
    if (typeof v !== "object" || v === null) return StringOf(idScalar(v, name));
    const id = storedId(v);
    if (id === undefined) throw fail(CODE_WRITE, `${name} was given an object; give a value, a record or an id`);
    return StringOf(id);
  };
  defineProperty(list, "add", {
    __proto__: null,
    value(row: unknown) {
      const now = current();
      const wanted = key(row);
      for (let i = 0; i < now.length; i += 1) if (key(now[i]) === wanted) return;
      const next = copyOf(now);
      push(next, row);
      write(next);
    },
  });
  defineProperty(list, "remove", {
    __proto__: null,
    value(row: unknown) {
      const now = current();
      const gone = key(row);
      const next: unknown[] = [];
      for (let i = 0; i < now.length; i += 1) if (key(now[i]) !== gone) push(next, now[i]);
      write(next);
    },
  });
  defineProperty(list, "set", {
    __proto__: null,
    value(rows2: readonly unknown[]) {
      if (!isArray(rows2)) throw fail(CODE_WRITE, `${name} is a list of records`);
      write(copyOf(rows2));
    },
  });
  return freeze(list);
}

function actionCtx(params: Params, rec: Recorder): Record<string, unknown> {
  const call = callCtx(params);
  return freeze({
    ...call,
    args: params.args ?? {},
    create(model: unknown, input: unknown) {
      if (typeof model !== "string") throw fail(CODE_WRITE, "ctx.create(model, values) takes a model id");
      return rec.create(model, values(input, undefined, `ctx.create(${model})`, rec));
    },
    delete(first: unknown, second: unknown) {
      rec.delete(first, second);
    },
    message(text: unknown) {
      if (typeof text !== "string") throw fail(CODE_WRITE, "ctx.message takes text");
      push(rec.messages, text);
    },
    moreCompanies() {
      const next = call["companiesNext"];
      if (typeof next !== "string") throw fail(CODE_COMPANIES_PAGE, "ctx.moreCompanies() asks for a next page of companies, and none follows (ctx.companiesNext is null)");
      rec.companiesNext = next;
    },
    after: freeze({
      mail(id: unknown, record: unknown, options?: unknown) {
        rec.sendMail(id, record, options);
      },
      job() {
        throw fail("ZN-M053", "ctx.after.job effects are declared but not run yet: they need the jobs outbox");
      },
    }),
    open(where: unknown) {
      rec.open(where);
    },
  });
}

/**
 * `actions.<name>.run` per record (or `.batch` over all of them); the write set of the run. `options` holds what
 * the action declares besides its reads, each key only when declared (the glue's one frozen object).
 */
export function action(
  run: (rows: unknown, ctx: unknown) => unknown,
  batchForm: boolean,
  model: string,
  reads: Shape,
  fields: Shape,
  batch: Batch,
  params: Params,
  options?: ActionOptions,
): WriteSet {
  const rec = new Recorder(model, options);
  const Draft = draftClass(reads, fields);
  const ctx = actionCtx(params, rec);
  if (batchForm) {
    const rows: Base[] = [];
    for (let i = 0; i < batch.length; i += 1) push(rows, new Draft(batch, i, rec));
    nothing(run(freeze(rows), ctx), "batch");
  } else {
    for (let i = 0; i < batch.length; i += 1) nothing(run(new Draft(batch, i, rec), ctx), "run");
  }
  return rec.result();
}

/** `suggest.<field>.get` per record: the proposed values of each (held for the frontend). */
export function suggest(get: (row: unknown) => unknown, shape: Shape, batch: Batch, absent?: readonly string[]): unknown[] {
  const Row = rowClass(shape, absent);
  const out: unknown[] = [];
  for (let i = 0; i < batch.length; i += 1) push(out, get(new Row(batch, i)));
  return out;
}

// ── Handles (ZN-M052 one hop away) ──

/** What every handle is: a related record's id, also in a private field, so a handle is told from an object with an `id`. */
class HandleBase {
  declare readonly id: bigint;
  readonly #id: bigint;
  constructor(id: bigint) {
    this.#id = id;
    // Defined, never assigned: a setter on Object.prototype named `id` would take it.
    defineProperty(this, "id", { __proto__: null, value: id, enumerable: true });
    freeze(this);
  }
  static {
    handleId = (v) => (#id in v ? v.#id : undefined);
  }
}
harden(HandleBase);

/**
 * A related record loaded by id only (`uses: (o) => [o.customer]`): an own `id`, and ZN-M052 for every other name,
 * so `o.customer.blocked` throws instead of giving `undefined`, also when the module does not see the target model.
 */
class Handle extends HandleBase {
  // Written out, as in `rowClass`.
  constructor(id: bigint) {
    super(id);
  }
}
refuseAll(Handle.prototype, onlyId);
harden(Handle);

/**
 * A draft's `children` or `ref_many` list its `uses` does not declare: anything but `add`, `remove` and
 * `set` (its length, its rows, iterating) throws ZN-M052, never an empty list a check would pass on.
 * `children` `add` needs no read, and `remove` takes only what the run added; `ref_many` `add` and `remove`
 * start from the current list, so they throw unless `set` ran first (`refList`), from when the list reads too.
 */
function unloaded(list: readonly unknown[], name: string): readonly unknown[] {
  // A handler without a prototype: every trap it leaves out would be read from Object.prototype.
  const handler = {
    __proto__: null,
    get(target: readonly unknown[], key: PropertyKey): unknown {
      if (key === "add" || key === "remove" || key === "set") return reflectGet(target, key) as unknown;
      throw fail(CODE_READ, `${name} is read but not declared in uses`);
    },
  } as ProxyHandler<readonly unknown[]>;
  return new ProxyOf(list, handler);
}

/** The entry of the created record `v` stands for (`createdOf`), if it stands for one. */
function createdEntry(v: unknown): CreatedEntry | undefined {
  return typeof v === "object" && v !== null ? weakGet(createdOf, v) : undefined;
}

/**
 * The handle of the record run `rec` created that `v` stands for, if it stands for one; a record another
 * run created is refused, never matched by its label.
 */
function createdHandle(v: unknown, rec: Recorder): CreatedHandle | undefined {
  const entry = createdEntry(v);
  if (entry === undefined) return undefined;
  if (entry.run !== rec.run) throw fail(CODE_WRITE, `the created record ${entry.handle.tmp} is not part of this run`);
  return entry.handle;
}

// ── Formulas compiled once ──

function compiled(ast: FormulaJson, dec: Decimal, money: FormulaMoney | undefined): Run {
  let byDec = weakGet(formulas, ast);
  if (byDec === undefined) {
    byDec = new WeakMapOf();
    weakSet(formulas, ast, byDec);
  }
  let entry = weakGet(byDec, dec);
  if (entry === undefined) {
    entry = { plain: undefined, money: new WeakMapOf() };
    weakSet(byDec, dec, entry);
  }
  if (money === undefined) return (entry.plain ??= compileFormula(ast, dec));
  let run = weakGet(entry.money, money);
  if (run === undefined) {
    run = compileFormula(ast, dec, money);
    weakSet(entry.money, money, run);
  }
  return run;
}

/**
 * `ast` as one function of a record: each node a closure made once, paths split once, literals parsed
 * once; values between nodes stay parsed (`Parsed`) and only the result is formatted. A field or literal
 * alone is its text as read; null when an operand has none or a division is by zero.
 */
export function compileFormula(ast: FormulaJson, dec: Decimal, money?: FormulaMoney): Run {
  if (holds(ast, "value")) {
    const text = ast.value;
    return () => text;
  }
  const cuts = cutsToCurrency(ast);
  if (cuts && money === undefined) throw fail(CODE_NO_DECIMALS, NO_DECIMALS);
  const ctx: MoneyCtx | undefined = money === undefined ? undefined : { d: 0, money };
  const run = compileNode(ast, dec, ctx);
  if (!cuts || ctx === undefined) {
    return (row) => {
      const v = run(row);
      return v === null || typeof v === "string" ? v : dec.formatDecimal(v);
    };
  }
  // The decimals, read once per record before any operand (decisions 7.20 "As built", MO1v): every cut to the
  // currency takes this one value, also inside a sum's terms.
  const at = hasOwn(ctx.money, "decimals") ? ctx.money.decimals : undefined;
  if (at === undefined) throw fail(CODE_NO_DECIMALS, NO_DECIMALS);
  const steps = pathSteps(at);
  return (row) => {
    ctx.d = decimalsOf(walk(row, steps));
    const v = run(row);
    return v === null || typeof v === "string" ? v : dec.formatDecimal(v);
  };
}

/**
 * An operand with a value, parsed: the one place an operand's text is parsed. Anything but a parsed value
 * goes to the parser, so a malformed literal (a number, say) throws its error.
 */
function parsed(v: string | Parsed, dec: Decimal): Parsed {
  return typeof v === "object" ? v : dec.parseDecimal(v);
}

function walk(row: Record<string, unknown>, steps: readonly string[]): unknown {
  let at: unknown = row;
  for (let i = 0; i < steps.length; i += 1) {
    if (at === null || at === undefined) return null;
    at = (at as Record<string, unknown>)[steps[i] ?? ""];
  }
  return at;
}

function compileNode(ast: FormulaJson, dec: Decimal, ctx: MoneyCtx | undefined): Node {
  if (holds(ast, "field")) {
    const steps = pathSteps(ast.field);
    return (row) => decimalOf(walk(row, steps));
  }
  if (holds(ast, "value")) {
    // A malformed literal stays text and throws only where an operation takes it.
    const value: Operand = dec.isDecimal(ast.value) ? parsed(ast.value, dec) : ast.value;
    return () => value;
  }
  if (ast.op === "sum") {
    const steps = pathSteps(ast.path);
    const path = ast.path;
    const term = compileNode(ast.of, dec, ctx);
    const mixed = mixCheck(ast, ctx);
    return (row) => {
      const items = walk(row, steps);
      if (mixed !== undefined && isArray(items)) mixed(row, items as Record<string, unknown>[]);
      if (!isArray(items)) throw new TypeErrorOf(`${path} is not a list of records`);
      const present: Parsed[] = [];
      const list = items as Record<string, unknown>[];
      for (let i = 0; i < list.length; i += 1) {
        const v = term(list[i] ?? {});
        if (v !== null) push(present, parsed(v, dec));
      }
      return dec.sumParsed(present);
    };
  }
  if (ast.op === "round") {
    const x = compileNode(ast.args[0], dec, ctx);
    const { scale } = ast;
    const mode = modeOf(ast);
    if (scale === CURRENCY_SCALE) {
      const at = currencyCtx(ctx);
      return (row) => {
        const a = x(row);
        return a === null ? null : dec.roundParsed(parsed(a, dec), at.d, mode);
      };
    }
    return (row) => {
      const a = x(row);
      return a === null ? null : dec.roundParsed(parsed(a, dec), scale, mode);
    };
  }
  const x = compileNode(ast.args[0], dec, ctx);
  const y = compileNode(ast.args[1], dec, ctx);
  switch (ast.op) {
    case "add":
      return (row) => {
        const a = x(row);
        const b = y(row);
        return a === null || b === null ? null : dec.addParsed(parsed(a, dec), parsed(b, dec));
      };
    case "sub":
      return (row) => {
        const a = x(row);
        const b = y(row);
        return a === null || b === null ? null : dec.subParsed(parsed(a, dec), parsed(b, dec));
      };
    case "mul": {
      if (!holds(ast, "scale")) {
        return (row) => {
          const a = x(row);
          const b = y(row);
          if (a === null || b === null) return null;
          const l = parsed(a, dec);
          const r = parsed(b, dec);
          return dec.mulParsed(l, r, l.scale + r.scale);
        };
      }
      const { scale } = ast;
      const mode = modeOf(ast);
      if (scale === CURRENCY_SCALE) {
        const at = currencyCtx(ctx);
        return (row) => {
          const a = x(row);
          const b = y(row);
          return a === null || b === null ? null : dec.mulParsed(parsed(a, dec), parsed(b, dec), at.d, mode);
        };
      }
      return (row) => {
        const a = x(row);
        const b = y(row);
        return a === null || b === null ? null : dec.mulParsed(parsed(a, dec), parsed(b, dec), scale, mode);
      };
    }
    default: {
      const { scale } = ast;
      const mode = modeOf(ast);
      if (scale === CURRENCY_SCALE) {
        const at = currencyCtx(ctx);
        return (row) => {
          const a = x(row);
          const b = y(row);
          if (a === null || b === null) return null;
          if (typeof b === "object" ? b.units === 0n : exec(ZERO, b) !== null) return null;
          return dec.divParsed(parsed(a, dec), parsed(b, dec), at.d, mode);
        };
      }
      return (row) => {
        const a = x(row);
        const b = y(row);
        if (a === null || b === null) return null;
        // A literal that is not text (a number 0, say) tests as its text, as the text evaluator did.
        if (typeof b === "object" ? b.units === 0n : exec(ZERO, b) !== null) return null;
        return dec.divParsed(parsed(a, dec), parsed(b, dec), scale, mode);
      };
    }
  }
}

// ── The glue's data, frozen ──

/**
 * `data` frozen all the way down and returned: the glue's `__znS` (JSON: plain objects, arrays and
 * primitives), so neither a shape nor a formula's syntax tree changes after a record class or a compiled
 * formula was made from it (both are kept per object, `rowClass`, `compiled`).
 */
export function frozen<T>(data: T): T {
  if (typeof data === "object" && data !== null) {
    const names = keys(data);
    for (let i = 0; i < names.length; i += 1) frozen((data as Record<string, unknown>)[names[i] ?? ""]);
    freeze(data);
  }
  return data;
}

/**
 * The glue's `__znS` from the JSON text the glue holds: parsed with the `JSON.parse` captured at load and
 * frozen all the way down (`frozen`). JSON, not an object literal in the bundle, so a key named
 * `__proto__` stays a key and never sets a prototype.
 */
export function frozenJson(text: string): unknown {
  return frozen(parseJson(text) as unknown);
}

/** The steps of a dotted path (`lines.amount`), split with the captured string methods only. */
function pathSteps(path: string): string[] {
  const steps: string[] = [];
  let from = 0;
  for (let dot = indexOf(path, "."); dot >= 0; dot = indexOf(path, ".", from)) {
    push(steps, slice(path, from, dot));
    from = dot + 1;
  }
  push(steps, slice(path, from));
  return steps;
}

/** A formula node's rounding mode, read from the node itself (never from a patched Object.prototype). */
function modeOf(ast: FormulaJson): Rounding {
  return hasOwn(ast, "mode") && "mode" in ast ? (ast.mode ?? "half_up") : "half_up";
}

/** Whether the formula node `ast` has `key` of its own (`in` would also read a patched Object.prototype). */
function holds<K extends "field" | "value" | "scale">(ast: FormulaJson, key: K): ast is Extract<FormulaJson, { readonly [P in K]: unknown }> {
  return hasOwn(ast, key);
}

/** The names of a list of the glue's data as a set, walked by index (`new Set(list)` calls the array iterator). */
function setOf(list: readonly string[]): Set<string> {
  const set = new SetOf<string>();
  for (let i = 0; i < list.length; i += 1) setAdd(set, list[i] ?? "");
  return set;
}

// ── Lists without the realm's methods ──

/** The kind `encode` gives each item of a `ref_many` value. */
const REF: Col = freeze({ k: "ref" });

/** A copy of `list`, read by index (`[...list]` calls the array iterator). */
function copyOf<T>(list: readonly T[]): T[] {
  const out: T[] = [];
  for (let i = 0; i < list.length; i += 1) push(out, list[i] as T);
  return out;
}

/** The position of `item` in `list`, or -1, compared with `===` (`list.indexOf` could be replaced). */
function positionOf(list: readonly unknown[], item: unknown): number {
  for (let i = 0; i < list.length; i += 1) if (list[i] === item) return i;
  return -1;
}

/** `list` as `a, b, c` for an error text, or `none` (`list.join` could be replaced). */
function listText(list: readonly string[]): string {
  let text = "";
  for (let i = 0; i < list.length; i += 1) text = i === 0 ? (list[i] ?? "") : `${text}, ${list[i] ?? ""}`;
  return text === "" ? "none" : text;
}

/** `target[key] = value` as an own data property: never a setter on the prototype chain, never `__proto__`. */
function put(target: Record<string, unknown>, key: string, value: unknown): void {
  defineProperty(target, key, { __proto__: null, value, writable: true, enumerable: true, configurable: true });
}

/** The number of code points in `s`, read by index (`[...s]` calls the string iterator). */
function codePoints(s: string): number {
  let n = 0;
  for (let i = 0; i < s.length; i += 1) {
    const c = charCodeAt(s, i);
    if (c >= 0xd800 && c <= 0xdbff && i + 1 < s.length && charCodeAt(s, i + 1) >= 0xdc00 && charCodeAt(s, i + 1) <= 0xdfff) i += 1;
    n += 1;
  }
  return n;
}

/** Whether an action may write the field of `col`: its own `w` (a `w` on Object.prototype counts for nothing). */
function writable(col: Col): boolean {
  return hasOwn(col, "w") && col.w === true;
}

/** A getter throwing ZN-M052 on `proto` for each system column `loaded` does not hold. */
function refuseSystem(proto: object, loaded: Shape): void {
  for (let i = 0; i < SYSTEM_VALUES.length; i += 1) {
    const name = SYSTEM_VALUES[i] ?? "";
    if (hasOwn(loaded, name)) continue;
    defineProperty(proto, name, {
      __proto__: null,
      get() {
        throw fail(CODE_READ, `${name} is read but not declared in uses`);
      },
    });
  }
}

// ── Money in formulas (decisions 7.20 part 5) ──

/** What a cut to the currency rounds to, as the manifest writes it (`formula.ts` `CURRENCY_SCALE`). */
const CURRENCY_SCALE = "currency";
const NO_DECIMALS = "a formula cuts to the currency's decimals, but its evaluator was given none (internal)";

/**
 * The money context of a formula, from the glue (`glue.ts` `currencyReads`), each key only when it applies: the path
 * of the target currency's decimals, which every cut to the currency reads (once per record); and, for the run-time
 * mix check of a sum of children's money, the target's currency reference (into money only), each relation's
 * currency reference on its rows, the money fields of those rows (`lines.charge`: a sum whose term reads one is
 * checked, a sum of a decimal term never is) and the target's kind (into money every term is in the owner's
 * currency; into a decimal the terms share one).
 */
export interface FormulaMoney {
  readonly decimals?: string;
  readonly currency?: string;
  readonly terms?: Readonly<Record<string, string>>;
  readonly money?: readonly string[];
  readonly into?: "money" | "decimal";
}

/** A compiled formula: one function of a record. */
type Run = (row: Record<string, unknown>) => string | null;

/** A formula's compiled forms for one decimal library: without a money context, and per context. */
interface Compiled {
  plain: Run | undefined;
  readonly money: WeakMap<FormulaMoney, Run>;
}

/** The money context while a record is evaluated: `d` is the record's decimals, set before any operand. */
interface MoneyCtx {
  d: number;
  readonly money: FormulaMoney;
}

/** The context of a cut to the currency; one compiled without one is an internal error. */
function currencyCtx(ctx: MoneyCtx | undefined): MoneyCtx {
  if (ctx === undefined) throw fail(CODE_NO_DECIMALS, NO_DECIMALS);
  return ctx;
}

/** Whether a cut in `ast` rounds to the currency's decimals (`formula.ts` `hasCurrencyCut`, with own keys only). */
function cutsToCurrency(ast: FormulaJson): boolean {
  if (holds(ast, "field") || holds(ast, "value")) return false;
  if (ast.op === "sum") return cutsToCurrency(ast.of);
  if (holds(ast, "scale") && ast.scale === CURRENCY_SCALE) return true;
  for (let i = 0; i < ast.args.length; i += 1) {
    const arg = ast.args[i];
    if (arg !== undefined && cutsToCurrency(arg)) return true;
  }
  return false;
}

/** The fields `ast` reads, relative to its record, into `out`. */
function fieldsOf(ast: FormulaJson, prefix: string, out: string[]): void {
  if (holds(ast, "field")) {
    push(out, prefix + ast.field);
    return;
  }
  if (holds(ast, "value")) return;
  if (ast.op === "sum") {
    fieldsOf(ast.of, `${prefix}${ast.path}.`, out);
    return;
  }
  for (let i = 0; i < ast.args.length; i += 1) {
    const arg = ast.args[i];
    if (arg !== undefined) fieldsOf(arg, prefix, out);
  }
}

/** A currency reference's value as text: an id, or a related record's `id`; null for none. */
function currencyKey(v: unknown): string | null {
  if (v === null || v === undefined) return null;
  if (typeof v === "string") return v;
  if (typeof v === "bigint" || typeof v === "number") return StringOf(v);
  if (typeof v === "object") return currencyKey((v as Record<string, unknown>)["id"]);
  throw new TypeErrorOf(`a currency reference is ${typeof v}`);
}

/**
 * The run-time mix check of `sum` (ZN-H871), when the context names the relation's currency (and into money the
 * record's own) and the term reads one of its money fields; undefined otherwise. Every row counts, also one whose
 * term is null, and a null currency never mixes.
 */
function mixCheck(sum: Extract<FormulaJson, { readonly op: "sum" }>, ctx: MoneyCtx | undefined): ((row: Record<string, unknown>, items: readonly Record<string, unknown>[]) => void) | undefined {
  if (ctx === undefined) return undefined;
  const { money } = ctx;
  const terms = hasOwn(money, "terms") ? money.terms : undefined;
  const owner = hasOwn(money, "currency") ? money.currency : undefined;
  const fields = hasOwn(money, "money") ? money.money : undefined;
  const into = hasOwn(money, "into") ? money.into : "money";
  if (terms === undefined || fields === undefined || !hasOwn(terms, sum.path)) return undefined;
  const step = terms[sum.path] ?? "";
  const moneyFields = setOf(fields);
  const read: string[] = [];
  fieldsOf(sum.of, `${sum.path}.`, read);
  let reads = false;
  for (let i = 0; i < read.length; i += 1) if (setHas(moneyFields, read[i] ?? "")) reads = true;
  if (!reads) return undefined;
  const path = sum.path;
  if (into === "decimal") {
    return (_row, items) => {
      let first: string | null = null;
      for (let i = 0; i < items.length; i += 1) {
        const c = currencyKey((items[i] ?? {})[step]);
        if (c === null) continue;
        if (first === null) first = c;
        else if (c !== first) throw fail(CODE_MIXED, `the sum of ${path} adds amounts in two currencies`);
      }
    };
  }
  if (owner === undefined) return undefined;
  const ownerSteps = pathSteps(owner);
  return (row, items) => {
    const mine = currencyKey(walk(row, ownerSteps));
    if (mine === null) return;
    for (let i = 0; i < items.length; i += 1) {
      const c = currencyKey((items[i] ?? {})[step]);
      if (c !== null && c !== mine) throw fail(CODE_MIXED, `the sum of ${path} adds an amount in another currency than this record's`);
    }
  };
}

/** A record's currency decimals, checked: null is ZN-H411, anything but a whole number from 0 to 18 ZN-S363. */
function decimalsOf(v: unknown): number {
  if (v === null || v === undefined) throw fail(CODE_NO_CURRENCY, "this record's currency has no decimals (no currency, or one the caller cannot read)");
  const n = typeof v === "bigint" || typeof v === "number" ? NumberOf(v) : typeof v === "string" && exec(DIGITS, v) !== null ? NumberOf(v) : -1;
  if (!isInteger(n) || n < 0 || n > MAX_CURRENCY_DECIMALS) {
    const shown = typeof v === "string" || typeof v === "number" || typeof v === "bigint" ? StringOf(v) : typeof v;
    throw fail(CODE_DECIMALS, `a currency's decimals are ${shown}, not a whole number from 0 to ${StringOf(MAX_CURRENCY_DECIMALS)}`);
  }
  return n;
}

// ── Action options and plain JSON data | #919 ──

/** The targets of an action that declares none (decisions 4.5). */
const DEFAULT_TARGETS: readonly string[] = freeze(["current"]);

/** An empty or all-whitespace name, with whitespace as the host's write set reader counts it (Rust's `trim`). */
const BLANK = /^\p{White_Space}*$/u;

/**
 * The most levels of lists and objects a filter in `ctx.open` nests (the filter itself is level 1): the host parses
 * a write set with serde_json's recursion stop of 128 on, which reads at most 127 levels, and the write set's root
 * and its `open` take two, so a deeper filter could never reach the host's checks (`zn-runtime` `quickjs/from_js.rs`).
 */
export const MAX_OPEN_FILTER_DEPTH = 125;

/**
 * The most levels of lists and objects a json value an action writes nests (the value itself is level 1): what the
 * same parse reads less the four levels around it, the write set's root, its `ops`, the op and its `values`.
 */
export const MAX_JSON_DEPTH = 123;

/** The recorder of `record` when it is an action draft, read from its private field (a proxy or any other object has none). */
function draftRecorder(record: unknown): Recorder | undefined {
  if (typeof record !== "object" || record === null) return undefined;
  try {
    return recorderOf(record as DraftBase);
  } catch {
    // Reading a private field of an object that lacks it throws a TypeError, without running module code.
    return undefined;
  }
}

/** What an action declares besides its reads, as the glue passes it: each key only when the manifest has it. */
export interface ActionOptions {
  /** The fields of its records it may set (left out: every writable one). */
  readonly writes?: readonly string[];
  /** The mails `ctx.after.mail` may send (left out: none). */
  readonly sends?: readonly string[];
  /** The targets `ctx.open` may name (left out: `current`, decisions 4.5). */
  readonly targets?: readonly string[];
  /** The fields it may set that are part of a unique key of its model (left out: none): their writes keep their order. */
  readonly unique?: readonly string[];
}

/**
 * The list `key` of `options`, read only when `options` owns it: module code could put the key on
 * Object.prototype, and an inherited `targets` would widen what `ctx.open` may name.
 */
function optionList(options: ActionOptions | undefined, key: keyof ActionOptions): readonly string[] | undefined {
  return options !== undefined && hasOwn(options, key) ? options[key] : undefined;
}

/**
 * A copy of `value` (at `at`, for the error texts) when it is plain JSON data: null, a boolean, a finite number, a
 * string, an array or an object literal (its prototype `Array.prototype`, `Object.prototype` or `null`) with string
 * keys, all the way down; `bad` otherwise, for a record (a created one's handle is a plain object too), for a value
 * that holds itself (`onPath`, the objects being walked) and for one nested deeper than `most`.
 * Walked by index with the captured built-ins, each property read once, so the copy is what was checked.
 */
function plainJson(value: unknown, at: string, bad: (why: string) => never, onPath: Set<object>, depth: number, most: number): unknown {
  if (value === null || typeof value === "string" || typeof value === "boolean") return value;
  if (typeof value === "number") return isFinite(value) ? value : bad(`${at} is ${StringOf(value)}, which JSON cannot hold`);
  if (typeof value === "bigint") return bad(`${at} is a bigint, which JSON cannot hold: write an id as a number or as its decimal text`);
  if (typeof value !== "object") return bad(`${at} is ${typeof value === "undefined" ? "undefined" : `a ${typeof value}`}, not JSON data`);
  if (setHas(onPath, value)) return bad(`${at} holds itself`);
  if (depth > most) return bad(`${at} nests a list or an object deeper than ${StringOf(most)} levels, past what the host reads`);
  if (createdEntry(value) !== undefined || storedId(value) !== undefined) return bad(`${at} is a record, not JSON data: write its id as a number or as its decimal text`);
  if (getOwnPropertySymbols(value).length > 0) return bad(`${at} has a symbol key, not JSON data`);
  const prototype: unknown = getPrototypeOf(value);
  setAdd(onPath, value);
  let out: unknown[] | Record<string, unknown>;
  if (isArray(value)) {
    if (prototype !== arrayPrototype) return bad(`${at} is not a plain array`);
    const list: readonly unknown[] = value;
    const copy: unknown[] = [];
    for (let i = 0; i < list.length; i += 1) push(copy, plainJson(list[i], `${at}/${StringOf(i)}`, bad, onPath, depth + 1, most));
    out = copy;
  } else {
    if (prototype !== objectPrototype && prototype !== null) return bad(`${at} is not a plain object`);
    const copy: Record<string, unknown> = {};
    const given = entries(value);
    for (let i = 0; i < given.length; i += 1) {
      const pair = given[i];
      const key = pair?.[0] ?? "";
      put(copy, key, plainJson(pair?.[1], `${at}.${keyText(key)}`, bad, onPath, depth + 1, most));
    }
    out = copy;
  }
  setDelete(onPath, value);
  return out;
}

// ── What a value stands for, and what an action returns | #977, #980 ──

/** The id of the stored record `v` is (a record of a batch or a handle), `undefined` for any other object. */
function storedId(v: object): bigint | undefined {
  return isRecord(v) ? recordId(v) : handleId(v);
}

/** Whether `row` is one of `rows`, a loaded `children` list: a parent's rows are one run of their nested batch. */
function isRowOf(row: unknown, rows: readonly unknown[]): row is RecordBase {
  if (rows.length === 0 || typeof row !== "object" || row === null || !isRecord(row)) return false;
  const first = rows[0] as RecordBase;
  const at = rowOf(row) - rowOf(first);
  return frameOf(row) === frameOf(first) && at >= 0 && at < rows.length;
}

/** `list`, which `encode` took, as a `ref_many` reads it back: each item as `readRef` gives it, an id of a loaded row as that row. */
function linkedRows(list: readonly unknown[], rows: readonly unknown[]): readonly unknown[] {
  let byId: Map<bigint, unknown> | undefined;
  const out: unknown[] = [];
  for (let i = 0; i < list.length; i += 1) {
    const v = list[i];
    let row: unknown = null;
    if (typeof v !== "object") {
      if (byId === undefined) {
        byId = new MapOf<bigint, unknown>();
        for (let j = 0; j < rows.length; j += 1) mapSet(byId, storedId(rows[j] as object) ?? 0n, rows[j]);
      }
      row = mapGet(byId, BigIntOf(v as bigint | number | string)) ?? null;
    }
    push(out, readRef(v, row));
  }
  return out;
}

/** Refuses what an action's `form` returned: it writes through its records and `ctx`, so a result would be lost unseen. */
function nothing(result: unknown, form: "run" | "batch"): void {
  if (result !== undefined) throw fail(CODE_WRITE, `${form} returned a value: an action returns nothing, it writes through its records and ctx`);
}

/** The copy of json value `v` (at `at`) a write set holds, at `depth` levels in; anything JSON cannot hold is ZN-M055. */
function jsonValue(v: unknown, at: string, onPath: Set<object>, depth: number): unknown {
  return plainJson(v, at, (why) => { throw fail(CODE_WRITE, why); }, onPath, depth, MAX_JSON_DEPTH);
}

/** A model id as `model()` takes it. */
const MODEL_ID = /^[a-z][a-z0-9]*(?:_[a-z0-9]+)*:[a-z][a-z0-9]*(?:_[a-z0-9]+)*$/;

/** `model` for an error text: repeated only when it has the shape of a model id, else it may be a record's own text. */
function modelText(model: string): string {
  return exec(MODEL_ID, model) !== null ? `a ${model}` : "of the model named";
}

/** A key of a json value that an error text may repeat: a plain name, as a field's is. */
const PLAIN_KEY = /^[A-Za-z0-9_]{1,63}$/;

/** `key` for the path in an error text: `*` when it is no plain name, since it may be a record's own text. */
function keyText(key: string): string {
  return exec(PLAIN_KEY, key) !== null ? key : "*";
}

// ── What an action reads back of what it wrote | #980 ──

/** The least and greatest value of an `int` column (64 bits) and of a `date` column (32 bits, in days). */
const MAX_INT = 9223372036854775807n;
const MIN_INT = -9223372036854775808n;
const MAX_DAY = 2147483647;
const MIN_DAY = -2147483648;

/** Refuses a record given as field values: it has none of its own, so it would write nothing. */
function noRecord(input: object, what: string): void {
  if (createdEntry(input) === undefined && storedId(input) === undefined) return;
  throw fail(CODE_WRITE, `${what} was given a record, not field values: name each field to copy ({ product: line.product }), since a record spreads to nothing`);
}

/** The id a reference was given as a bigint, a safe integer or decimal digits; anything else is ZN-M055, a shipped key too. */
function idScalar(v: unknown, name: string): bigint {
  if (typeof v === "bigint" || (typeof v === "number" && isSafeInteger(v)) || (typeof v === "string" && exec(DIGITS, v) !== null)) return BigIntOf(v);
  throw fail(CODE_WRITE, `${name} was given a ${typeof v === "string" ? "text" : typeof v} that is not an id: give a record or an id (a shipped key is no id)`);
}

/** What field `loaded` of an added row reads after it was given `v` (`json`: as the write set holds it). */
function readBack(v: unknown, json: unknown, loaded: Col | undefined): unknown {
  if (loaded?.k === "json") return json;
  if (loaded?.k === "ref") return readRef(v, null);
  if (loaded?.k === "ref_many" && isArray(v)) return freeze(linkedRows(v, NONE));
  return v;
}

/**
 * A reference, which `encode` took, as it reads once written: `before` when `v` is its id, else a record known by that
 * id only (`Linked`); a record given is that record, and one this run created reads as `Pending`.
 */
function readRef(v: unknown, before: unknown): unknown {
  if (v === null || v === undefined) return null;
  if (typeof v === "object") {
    const entry = createdEntry(v);
    return entry === undefined || isCreatedRow(v) ? v : createdRow(entry, new Pending({}));
  }
  const id = BigIntOf(v as bigint | number | string);
  if (typeof before === "object" && before !== null && storedId(before) === id) return before;
  return new Linked(id);
}

/** `row`, made the stand-in of the created record of `entry`. */
function createdRow(entry: CreatedEntry, row: CreatedBase): object {
  weakSet(createdOf, row, entry);
  return row;
}

let givenOf!: (row: CreatedBase) => Readonly<Record<string, unknown>>;
/** Whether `v` is a row of a record this run created, by its private field. */
let isCreatedRow!: (v: object) => boolean;

/** What every row of a record this run created holds: the values the action gave it. */
class CreatedBase {
  readonly #given: Readonly<Record<string, unknown>>;
  constructor(given: Readonly<Record<string, unknown>>) {
    this.#given = given;
    freeze(this);
  }
  static {
    givenOf = (row) => row.#given;
    isCreatedRow = (v) => #given in v;
  }
}
harden(CreatedBase);

type CreatedClass = new (given: Readonly<Record<string, unknown>>) => CreatedBase;
const createdClasses = new WeakMapOf<Col, CreatedClass>();

const notKnown = (name: string): string => `${name} of a record this run creates is not known before it is saved: read only what the action gave it`;

/** A record this run created, as a reference to it reads: the values it was given stay with the action, so every name is ZN-M052. */
class Pending extends CreatedBase {
  // Written out, as in `rowClass`.
  constructor(given: Readonly<Record<string, unknown>>) {
    super(given);
  }
}
refuseAll(Pending.prototype, (name) => `${name} of a record this run creates is not read through a reference: use the value the action gave it, and what the save decides in a later run`);
harden(Pending);

/** A stored record the action linked by its id: its `id`, and ZN-M052 for every other name. */
class Linked extends HandleBase {
  // Written out, as in `rowClass`.
  constructor(id: bigint) {
    super(id);
  }
}
refuseAll(Linked.prototype, (name) => `${name} is read of a record this run linked by its id: only its id is known, since the run loads records before the action starts`);
harden(Linked);

/**
 * The class of a row `add` gave a `children` list (`loaded`, as `uses` declares it): of the declared fields, those the
 * action gave. Its id, its computed values and any default are the save's, so any other name is ZN-M052.
 */
function createdClass(loaded: Col | undefined): CreatedClass {
  // A list `uses` does not declare is never read (`unloaded`).
  if (loaded === undefined) return Pending;
  const found = weakGet(createdClasses, loaded);
  if (found !== undefined) return found;
  const Row: CreatedClass = class extends CreatedBase {
    // Written out, as in `rowClass`.
    constructor(given: Readonly<Record<string, unknown>>) {
      super(given);
    }
  };
  const proto = Row.prototype as object;
  const absent = hasOwn(loaded, "a") ? (loaded.a ?? NONE) : NONE;
  for (let i = 0; i < absent.length; i += 1) refuse(proto, absent[i] ?? "", (name) => `${name} is read but not declared in uses`);
  // A system column is the save's, declared or not.
  for (let i = 0; i < SYSTEM_VALUES.length; i += 1) refuse(proto, SYSTEM_VALUES[i] ?? "", notKnown);
  const shape = hasOwn(loaded, "s") && loaded.s !== undefined ? entries(loaded.s) : [];
  for (let i = 0; i < shape.length; i += 1) {
    const name = shape[i]?.[0] ?? "";
    const json = shape[i]?.[1].k === "json";
    if (hasOwn(proto, name)) continue;
    defineProperty(proto, name, {
      __proto__: null,
      get(this: CreatedBase) {
        const given = givenOf(this);
        if (!hasOwn(given, name)) throw fail(CODE_READ, notKnown(name));
        return json ? jsonValue(given[name], name, new SetOf<object>(), 1) : given[name];
      },
    });
  }
  refuseAll(proto, notKnown);
  harden(Row);
  weakSet(createdClasses, loaded, Row);
  return Row;
}

/** The members of every object, listed as the library loads: a name put on `Object.prototype` later is none. */
const OBJECT_MEMBERS: ReadonlySet<string> = setOf(getOwnPropertyNames(objectPrototype));

/** Defines `name` on `proto` as a getter that throws ZN-M052 with `why`, unless it holds the name already. */
function refuse(proto: object, name: string, why: (name: string) => string): void {
  if (hasOwn(proto, name)) return;
  defineProperty(proto, name, {
    __proto__: null,
    get() {
      throw fail(CODE_READ, why(name));
    },
  });
}

/**
 * Makes every name `proto` and its objects do not hold throw ZN-M052 with `why`: the glue cannot name them all, since
 * a module does not see every model its records refer to. What the language itself reads (a symbol, a member of every
 * object, `toJSON`) stays. The proxy is a prototype of the SDK's own, its handler out of module code's reach, and is
 * hardened first, so hardening the class makes no brand check (`harden.ts`).
 */
function refuseAll(proto: object, why: (name: string) => string): void {
  const handler = {
    __proto__: null,
    get(target: object, key: PropertyKey): unknown {
      if (typeof key !== "string" || key === "toJSON" || setHas(OBJECT_MEMBERS, key)) return reflectGet(target, key) as unknown;
      throw fail(CODE_READ, why(key));
    },
  } as ProxyHandler<object>;
  setPrototypeOf(proto, harden(new ProxyOf(getPrototypeOf(proto) as object, handler)));
}

/** Why a name of a record loaded by its id only is refused. */
function onlyId(name: string): string {
  return `${name} is read but not declared in uses (only the id of this record is)`;
}

/** Why a name `uses` leaves out is refused. */
function undeclared(name: string): string {
  return `${name} is read but not declared in uses`;
}

/** Whether `fields`, the entries of a shape, hold nothing but system columns. */
function onlySystem(fields: readonly (readonly [string, Col])[]): boolean {
  for (let i = 0; i < fields.length; i += 1) {
    if (!setHas(SYSTEM_NAMES, fields[i]?.[0] ?? "")) return false;
  }
  return true;
}

/** The records of one model a run deleted: the stored ones by id, those it created by label, and how many. */
interface Gone {
  readonly ids: Set<bigint>;
  readonly labels: Set<string>;
  count: number;
}

/** A draft's `children` list between reads: the rows `add` gave, and the loaded rows the first `seen` deletes left. */
interface ChildState {
  readonly added: object[];
  left: readonly unknown[];
  seen: number;
}

/** Whether `record` is one of `gone`: a stored record or one the run created; false for anything else. */
function isGone(gone: Gone | undefined, record: unknown): boolean {
  if (gone === undefined || typeof record !== "object" || record === null) return false;
  // A loaded row first: it is the common case of a long list, and never one the run created.
  if (isRecord(record)) return setHas(gone.ids, recordId(record));
  const label = createdEntry(record)?.handle.tmp;
  if (label !== undefined) return setHas(gone.labels, label);
  const id = handleId(record);
  return id !== undefined && setHas(gone.ids, id);
}

/** A copy of `list` less the records of `gone`. */
function without(list: readonly unknown[], gone: Gone): unknown[] {
  const out: unknown[] = [];
  for (let i = 0; i < list.length; i += 1) if (!isGone(gone, list[i])) push(out, list[i]);
  return out;
}
