const __znHardener = (() => {// Hardening: freeze an object graph all the way down (decisions 4 "Compute purity is proven on the syntax
// tree", the run-time half). The compute check trusts a compute's locals because they come from the record
// or from the SDK; that holds only if nothing a local reaches is a place module code could have stored a
// function: not a record's class, its base classes or their prototypes, not a getter function on them, not
// `today()`'s object or its methods, not an SDK library's export. So every graph the SDK hands to module code
// is hardened once, when it is made: its own properties (read from the descriptors, so no getter runs; the
// getter and setter functions too), its prototype, its constructor and every function object reached with
// its own `prototype`. A hardened object is remembered, so a graph that shares it stops there, and the
// built-ins are never walked (the realm freezes them before the bundle, decisions 2.1).
//
// What it holds against: a property added, changed or removed, a prototype swapped, and a function stored on
// any object of the graph, its functions and their `prototype` objects included. What freezing cannot reach:
// the contents of a `Map`, `Set`, `WeakMap`, `WeakSet`, `WeakRef`, `Date` or `ArrayBuffer` (refused, see the
// brand checks below), and a Proxy, whose handler answers for it and which the realm gives no way to detect.
// SDK graphs hold none of the latter (the field chains' proxies are the runtime's own, their handlers out of
// reach), and a definition, which module code writes, is out of a compute's reach: the grammar refuses
// `this` and a function's own name, and strict code throws on `arguments.callee`, so no compute reaches its
// own entry.
//
// Not an SDK library module code imports: `libraries.ts` inlines it once, before every library, as
// `__znHardener`, and turns a library's own `import { hardener } from "./harden.ts"` into a binding of that
// one. So it has no imports, and `hardener` is the only name it declares at its top level.

/** Freezes `value` and everything reachable from it; returns `value`. Throws on what freezing cannot fix. */
                                        

/**
 * A hardener, made when a library loads: the built-ins it calls are captured then, before any module code
 * runs, and the built-ins it must not walk are listed then. With `every`, each object of the graph but a
 * function or an array pays for the brand checks, so a `Map` whose prototype was reset to `Object.prototype`
 * or a `Date` without one is refused too: for cold graphs made once per load (the runtime's values and
 * definitions). Without it, only an object whose prototype is not plain or already hardened pays, so a
 * record's class graph, made while records are read, throws nothing.
 */
       function hardener(every = false)         {
  /** Built-ins whose own state freezing does not reach: a hardened graph may not hold one. */
  const MUTABLE = ["Map", "Set", "WeakMap", "WeakSet", "WeakRef", "Date", "ArrayBuffer", "SharedArrayBuffer"];
  /** Global constructors and namespaces: never walked or frozen by a hardener (the realm's own). */
  const INTRINSICS = [
    "Object", "Function", "Array", "String", "Number", "Boolean", "BigInt", "Symbol", "Math", "JSON", "Reflect",
    "Promise", "RegExp", "Error", "EvalError", "RangeError", "ReferenceError", "SyntaxError", "TypeError",
    "URIError", "AggregateError", "Proxy", "DataView", "Atomics", "Intl", "Iterator", "FinalizationRegistry",
    "Int8Array", "Uint8Array", "Uint8ClampedArray", "Int16Array", "Uint16Array", "Int32Array", "Uint32Array",
    "Float32Array", "Float64Array", "BigInt64Array", "BigUint64Array", ...MUTABLE,
  ];
  const { freeze, getPrototypeOf, getOwnPropertyDescriptor, hasOwn } = Object;
  const { ownKeys, apply } = Reflect;
  const { isArray } = Array;
  const objectPrototype = Object.prototype;
  const ErrorOf = Error;
  const WeakSetOf = WeakSet;
  const weakHas = WeakSet.prototype.has;
  const weakAdd = WeakSet.prototype.add;
  const global = globalThis                                                ;
  const isObject = (v         )              => (typeof v === "object" && v !== null) || typeof v === "function";
  // Built-ins: each listed global, its prototype, and the prototypes of syntax-made functions and iterators.
  const builtins = new WeakSetOf        ();
  const builtin = (v         )       => {
    if (!isObject(v)) return;
    apply(weakAdd, builtins, [v]);
    const prototype = getOwnPropertyDescriptor(v, "prototype")?.value           ;
    if (isObject(prototype)) apply(weakAdd, builtins, [prototype]);
  };
  for (let i = 0; i < INTRINSICS.length; i += 1) builtin(global[INTRINSICS[i] ?? ""]);
  builtin(globalThis);
  builtin(getPrototypeOf(Uint8Array));
  builtin(getPrototypeOf(function* () {}));
  builtin(getPrototypeOf(async function () {}));
  builtin(getPrototypeOf(async function* () {}));
  const iteratorPrototype          = getPrototypeOf(getPrototypeOf([][Symbol.iterator]()));
  builtin(iteratorPrototype);
  // Brand checks: a method of each mutable built-in, which throws on any other receiver.
  const brands                                                                      = [];
  for (let i = 0; i < MUTABLE.length; i += 1) {
    const name = MUTABLE[i] ?? "";
    const prototype = (global[name]                                               )?.prototype;
    if (prototype === undefined) continue;
    const size = getOwnPropertyDescriptor(prototype, "size")?.get ?? getOwnPropertyDescriptor(prototype, "byteLength")?.get;
    const method = (getOwnPropertyDescriptor(prototype, "has") ?? getOwnPropertyDescriptor(prototype, "getTime") ?? getOwnPropertyDescriptor(prototype, "deref"))?.value                                                               ;
    const probe = size ?? method;
    if (probe !== undefined) brands[brands.length] = { name, check: (v) => apply(probe, v, size === undefined ? [v] : []) };
  }
  const isBrand = (v        , check                        )          => {
    try {
      check(v);
      return true;
    } catch {
      return false;
    }
  };
  const hardened = new WeakSetOf        ();
  return function harden   (value   )    {
    if (!isObject(value)) return value;
    // A stack by index: no array method, which module code could have replaced in a realm left open.
    const stack           = [value];
    let top = 1;
    while (top > 0) {
      top -= 1;
      const at = stack[top];
      if (at === undefined || apply(weakHas, hardened, [at]) || apply(weakHas, builtins, [at])) continue;
      // With `every`, each object but a function or an array pays for the checks, each of which throws when it
      // fails; without it, only one that inherits from something other than a plain object, null or what this
      // hardener already hardened (an SDK class's prototype), so a record's class graph costs no throw at all.
      const prototype          = getPrototypeOf(at);
      const plain = !every && (prototype === null || prototype === objectPrototype || apply(weakHas, hardened, [prototype]));
      for (let i = 0; !plain && typeof at !== "function" && !isArray(at) && i < brands.length; i += 1) {
        const brand = brands[i];
        if (brand !== undefined && isBrand(at, brand.check)) throw new ErrorOf(`a ${brand.name} cannot be hardened: freezing it leaves its contents open to change`);
      }
      freeze(at);
      apply(weakAdd, hardened, [at]);
      const keys = ownKeys(at);
      for (let i = 0; i < keys.length; i += 1) {
        const descriptor = getOwnPropertyDescriptor(at, keys[i] ?? "");
        if (descriptor === undefined) continue;
        // Own keys only: a descriptor inherits from Object.prototype.
        const parts = [hasOwn(descriptor, "value") ? descriptor.value : undefined, hasOwn(descriptor, "get") ? descriptor.get : undefined, hasOwn(descriptor, "set") ? descriptor.set : undefined];
        for (let j = 0; j < 3; j += 1) {
          const part          = parts[j];
          if (isObject(part)) {
            stack[top] = part;
            top += 1;
          }
        }
      }
      if (isObject(prototype)) {
        stack[top] = prototype;
        top += 1;
      }
    }
    return value;
  };
}
return hardener;
})();
const { compare } = (() => {// @znova/sdk/decimal: exact arithmetic on the canonical decimal strings logic receives and returns for
// decimal and money fields (docs/decisions.md section 2.1): `-?(0|[1-9][0-9]*)(\.[0-9]+)?`. Inside, a value
// is a BigInt count of 10^-scale units, so nothing is ever a float.
//
//   import { add, mul, compare } from "@znova/sdk/decimal";
//   const amount = mul(quantity, price, 2);              // rounded half away from zero to 2 decimals
//
// A chain of operations can parse each input once and format only its result: `parseDecimal`, the
// `*Parsed` functions (the same arithmetic on `Parsed` values, as exact and unbounded) and `formatDecimal`.
// Formula computes run that way (`records.ts` `compileFormula`).
//
//   const total = formatDecimal(addParsed(mulParsed(parseDecimal(q), parseDecimal(p), 2), parseDecimal(fee)));
//
// zn-build inlines this file into a module's logic bundle when a logic file imports from it, so it stays
// erasable TypeScript with no imports, its public surface is its `export function` declarations, and it
// uses only what the logic runtime offers (no Intl, no Date).

/**
 * How a result with more decimals than asked is cut: `half_up` rounds a half away from zero (the
 * default, as on paper), `half_even` a half to the even neighbour (banker's rounding), `down` toward
 * zero, `up` away from zero, `floor` toward negative and `ceiling` toward positive infinity.
 */
                                                                                     


const MODES                      = ["half_up", "half_even", "down", "up", "floor", "ceiling"];

/** The most decimals a result may ask for: Postgres `numeric` keeps at most 16383 after the point. */
const MAX_SCALE = 16383;

// ── Built-ins captured when the library loads ──
// A logic bundle opens with the SDK libraries, so these lines run before any module code, which shares
// the realm and could replace a static (`Number.isSafeInteger`), a global (`globalThis.BigInt`) or a
// prototype method (`String.prototype.padStart`, `RegExp.prototype.exec`) before a formula runs. Every
// call this file makes at call time goes through one of these (error texts included: the list of modes is
// joined here), and lists are walked by index, never iterated (decisions 4
// "Module code cannot replace what the bundle's libraries call").
const BigIntOf = BigInt;
const RangeErrorOf = RangeError;
const StringOf = String;
const { isSafeInteger } = Number;
const { stringify } = JSON;
const callOf = Function.prototype.call;
const bindOf = Function.prototype.bind;
/** `method` as a function of its receiver (`slice(text, 1)` for `text.slice(1)`), which looks nothing up when called. */
function uncurry                           (method                            )                             {
  return bindOf.call(callOf, method)                              ;
}
const slice = uncurry(String.prototype.slice)                                                         ;
const indexOf = uncurry(String.prototype.indexOf)                                            ;
const padStart = uncurry(String.prototype.padStart)                                                          ;
const push = uncurry(Array.prototype.push)                                     ;
/** The modes for an error text, joined when the library loads (`MODES.join` could be replaced later). */
const MODE_LIST = MODES.join(", ");

/**
 * A decimal as `units` x 10^-`scale`: what `parseDecimal` and the `*Parsed` functions return. `scale` is a
 * whole number from 0 up (the decimals written, trailing zeros kept), never capped; a value made by hand
 * must keep that, or the result means nothing.
 */
                         
                         
                         
 

function parse(text        )         {
  if (typeof text !== "string" || !canonical(text)) {
    throw new RangeErrorOf(`${stringify(text)} is not a decimal string such as "-12.50"`);
  }
  const negative = text[0] === "-";
  const body = negative ? slice(text, 1) : text;
  const dot = indexOf(body, ".");
  const fraction = dot < 0 ? "" : slice(body, dot + 1);
  const units = BigIntOf((dot < 0 ? body : slice(body, 0, dot)) + fraction);
  return { units: negative ? -units : units, scale: fraction.length };
}

/** A result's scale and rounding mode, checked before any arithmetic. */
function checkCut(scale        , mode          )       {
  if (!isSafeInteger(scale) || scale < 0 || scale > MAX_SCALE) {
    throw new RangeErrorOf(`scale must be a whole number from 0 to ${MAX_SCALE}, got ${StringOf(scale)}`);
  }
  if (!isMode(mode)) throw new RangeErrorOf(`${stringify(mode)} is not a rounding mode: use ${MODE_LIST}`);
}

/** `units` 10^-scale as canonical text with exactly `scale` decimals; zero is never negative. */
function format(units        , scale        )         {
  const negative = units < 0n;
  const digits = padStart(`${negative ? -units : units}`, scale + 1, "0");
  const whole = slice(digits, 0, digits.length - scale);
  const text = scale === 0 ? whole : `${whole}.${slice(digits, digits.length - scale)}`;
  return negative ? `-${text}` : text;
}

/** `n / d` as a whole number, cut by `mode`. */
function divide(n        , d        , mode          )         {
  if (d === 0n) throw new RangeErrorOf("division by zero");
  const quotient = n / d;
  const remainder = n % d;
  if (remainder === 0n) return quotient;
  const negative = n < 0n !== d < 0n;
  const away = negative ? quotient - 1n : quotient + 1n;
  const twice = 2n * (remainder < 0n ? -remainder : remainder);
  const half = d < 0n ? -d : d;
  switch (mode) {
    case "down":
      return quotient;
    case "up":
      return away;
    case "floor":
      return negative ? away : quotient;
    case "ceiling":
      return negative ? quotient : away;
    case "half_up":
      return twice >= half ? away : quotient;
    case "half_even":
      return twice > half || (twice === half && quotient % 2n !== 0n) ? away : quotient;
  }
}

/** Units at scale `from` as units at scale `to`, cut by `mode` when decimals are dropped. */
function rescale(units        , from        , to        , mode          )         {
  return to >= from ? units * 10n ** BigIntOf(to - from) : divide(units, 10n ** BigIntOf(from - to), mode);
}

/** Whether `text` is a canonical decimal string (trailing zeros allowed). */
       function isDecimal(text        )          {
  return typeof text === "string" && canonical(text);
}

/** `a + b`, exact, with the larger of their two numbers of decimals. */
       function add(a        , b        )         {
  return formatDecimal(addParsed(parse(a), parse(b)));
}

/** `a - b`, exact, with the larger of their two numbers of decimals. */
       function sub(a        , b        )         {
  return formatDecimal(subParsed(parse(a), parse(b)));
}

/** `a x b` with `scale` decimals, the exact product cut by `mode`. */
       function mul(a        , b        , scale        , mode           = "half_up")         {
  checkCut(scale, mode);
  const x = parse(a);
  return format(product(x, parse(b), scale, mode), scale);
}

/** `a / b` with `scale` decimals, cut by `mode`; a zero `b` throws. */
       function div(a        , b        , scale        , mode           = "half_up")         {
  checkCut(scale, mode);
  const x = parse(a);
  return format(quotient(x, parse(b), scale, mode), scale);
}

/** `a` with exactly `scale` decimals: padded with zeros, or cut by `mode`. */
       function round(a        , scale        , mode           = "half_up")         {
  checkCut(scale, mode);
  const x = parse(a);
  return format(rescale(x.units, x.scale, scale, mode), scale);
}

/** -1, 0 or 1 as `a` is below, equal to (whatever the decimals: "1.50" equals "1.5") or above `b`. */
       function compare(a        , b        )             {
  const x = parse(a);
  const y = parse(b);
  const scale = x.scale > y.scale ? x.scale : y.scale;
  const l = rescale(x.units, x.scale, scale, "down");
  const r = rescale(y.units, y.scale, scale, "down");
  return l < r ? -1 : l > r ? 1 : 0;
}

/** `values` added exactly, keeping the most decimals among them; "0" for none. One parse each, one format. */
       function sum(values                   )         {
  const parsed           = [];
  for (let i = 0; i < values.length; i += 1) push(parsed, parse(values[i] ?? ""));
  return formatDecimal(sumParsed(parsed));
}

// ── Parsed values: parse once, compute exactly, format once ──

/** `text` as a `Parsed` value; anything but a decimal string throws, as everywhere in this file. */
       function parseDecimal(text        )         {
  return parse(text);
}

/**
 * `value` as canonical text with exactly its scale's decimals; zero is never negative. A value that is not
 * `Parsed` (units not a BigInt, a scale that is not a whole number from 0 up) throws instead of printing
 * text that means nothing.
 */
       function formatDecimal(value        )         {
  const { units, scale } = value;
  if (typeof units !== "bigint" || !isSafeInteger(scale) || scale < 0) {
    throw new RangeErrorOf(`not a Parsed decimal: units must be a BigInt and scale a whole number from 0 up, got ${typeof units} and ${StringOf(scale)}`);
  }
  return format(units, scale);
}

/** `x + y`, exact, with the larger of their two scales (`add`). */
       function addParsed(x        , y        )         {
  const scale = x.scale > y.scale ? x.scale : y.scale;
  return { units: rescale(x.units, x.scale, scale, "down") + rescale(y.units, y.scale, scale, "down"), scale };
}

/** `x - y`, exact, with the larger of their two scales (`sub`). */
       function subParsed(x        , y        )         {
  const scale = x.scale > y.scale ? x.scale : y.scale;
  return { units: rescale(x.units, x.scale, scale, "down") - rescale(y.units, y.scale, scale, "down"), scale };
}

/** `x x y` at `scale`, the exact product cut by `mode` (`mul`); `x.scale + y.scale` keeps it exact. */
       function mulParsed(x        , y        , scale        , mode           = "half_up")         {
  checkCut(scale, mode);
  return { units: product(x, y, scale, mode), scale };
}

/** `x / y` at `scale`, cut by `mode` (`div`); a zero `y` throws. */
       function divParsed(x        , y        , scale        , mode           = "half_up")         {
  checkCut(scale, mode);
  return { units: quotient(x, y, scale, mode), scale };
}

/** `x` at exactly `scale`: padded with zeros, or cut by `mode` (`round`). */
       function roundParsed(x        , scale        , mode           = "half_up")         {
  checkCut(scale, mode);
  return { units: rescale(x.units, x.scale, scale, mode), scale };
}

/** `values` added exactly, at the largest scale among them; zero at scale 0 for none (`sum`). */
       function sumParsed(values                   )         {
  let scale = 0;
  for (let i = 0; i < values.length; i += 1) {
    const p = values[i];
    if (p !== undefined && p.scale > scale) scale = p.scale;
  }
  let total = 0n;
  for (let i = 0; i < values.length; i += 1) {
    const p = values[i];
    if (p !== undefined) total += rescale(p.units, p.scale, scale, "down");
  }
  return { units: total, scale };
}

/** The exact product of `x` and `y` in units of 10^-`scale`, cut by `mode`. */
function product(x        , y        , scale        , mode          )         {
  return rescale(x.units * y.units, x.scale + y.scale, scale, mode);
}

/** `x / y` in units of 10^-`scale`, cut by `mode`; a zero `y` throws. */
function quotient(x        , y        , scale        , mode          )         {
  const shift = scale - x.scale + y.scale;
  const n = shift >= 0 ? x.units * 10n ** BigIntOf(shift) : x.units;
  const d = shift >= 0 ? y.units : y.units * 10n ** BigIntOf(-shift);
  return divide(n, d, mode);
}

/** Whether `mode` is one of `MODES`, compared without a call (`includes` could be replaced). */
function isMode(mode         )                   {
  return mode === "half_up" || mode === "half_even" || mode === "down" || mode === "up" || mode === "floor" || mode === "ceiling";
}

/**
 * Whether `text` is a canonical decimal string, `-?(0|[1-9][0-9]*)(\.[0-9]+)?`: read character by
 * character with operators only, so no replaced method (`RegExp.prototype.exec`, which `test` calls) is
 * reached, and nothing is allocated.
 */
function canonical(text        )          {
  const n = text.length;
  let i = text[0] === "-" ? 1 : 0;
  if (i >= n) return false;
  if (text[i] === "0") i += 1;
  else {
    if (!digit(text[i])) return false;
    while (i < n && digit(text[i])) i += 1;
  }
  if (i === n) return true;
  if (text[i] !== "." || i + 1 === n) return false;
  for (i += 1; i < n; i += 1) if (!digit(text[i])) return false;
  return true;
}

function digit(c                    )          {
  return c !== undefined && c >= "0" && c <= "9";
}
return __znHardener()({ compare });
})();
const __znRuntime = (() => {// `@znova/sdk` inside a logic bundle (decisions 4 "Module authoring"). Model files are bundled as they
// are, and their imports of `model`, `extend`, `f`, `me` and `today` bind to these stand-ins: `model`
// and `extend` keep each file's sections by model id for the generated glue (`glue.ts`), and the field
// chains and condition helpers only have to evaluate, since what they declare was recorded at build time.
//
// An SDK library (`libraries.ts`): inlined in its own scope, no imports but types and the hardener.

const hardener = __znHardener;         

/** The value bound in the bundle for each name a model file may import from `@znova/sdk`. */
       const BUNDLED = ["always", "extend", "f", "me", "model", "never", "today"]         ;

// ── Built-ins captured when the library loads ──
// The bundle opens with the SDK libraries, so these lines run before any module code. A model file's top
// level runs before the next file's `model()` and before every glue call, and could replace
// `Map.prototype.get` or `Object.freeze` by then; `model()`, `extend()` and `definition()` call only these
// (decisions 4 "Module code cannot replace what the bundle's libraries call", as in `records.ts`).
const { freeze, getOwnPropertyDescriptors, getPrototypeOf, hasOwn, values } = Object;
const isArray = Array.isArray;
const objectPrototype = Object.prototype;
const arrayPrototype = Array.prototype;
const ErrorOf = Error;
const callOf = Function.prototype.call;
const bindOf = Function.prototype.bind;
/** `method` as a function of its receiver, which looks nothing up when called (`records.ts` `uncurry`). */
function uncurry                           (method                            )                             {
  return bindOf.call(callOf, method)                              ;
}
const mapGet = uncurry(Map.prototype.get)                                                   ;
const mapSet = uncurry(Map.prototype.set)                                                         ;
const mapHas = uncurry(Map.prototype.has)                                             ;
/**
 * Freezes all the way down every value this file hands to module code (`harden.ts`), with the brand checks on
 * every object: each graph here is made once per load (round 4 of the review of #119).
 */
const harden = hardener(true);

const sections = new Map                 ();

function keep(id        , def         )       {
  if (mapHas(sections, id)) throw new ErrorOf(`${id} is defined twice in the bundle`);
  freezeSections(def);
  mapSet(sections, id, def);
}

/**
 * Refuse a definition, section or entry that is not plain data, then harden the definition (`harden.ts`:
 * everything it holds, entry functions included, frozen all the way down), so no file of the bundle swaps
 * an entry's function after `model()` kept it, or stores on one: the glue reads `get` when it calls, and the build
 * proved only the computes written in the definition pure (ZN-M051, `purity.ts`). Plain data is an object
 * literal or an array (its prototype `Object.prototype`, `null` or, for an array, `Array.prototype`) whose
 * own properties are values, not getters or setters, read from their descriptors so no getter runs: an
 * inherited section or entry, a getter that answers differently later, or a function holding them would
 * each let a file change what the glue reads after the freeze.
 */
function freezeSections(def         )       {
  if (typeof def !== "object" || def === null || isArray(def)) throw new ErrorOf("a definition is not an object literal");
  for (const section of plainValues(def, "a definition")) {
    if (typeof section === "function") throw new ErrorOf("a section of a definition is a function, not plain data");
    if (typeof section !== "object" || section === null) continue;
    for (const entry of plainValues(section, "a section of a definition")) {
      if (typeof entry === "function") throw new ErrorOf("an entry of a section is a function, not plain data");
      if (typeof entry !== "object" || entry === null) continue;
      plainValues(entry, "an entry of a section");
    }
  }
  harden(def);
}

/** The own values of `value` (`what` in an error) when it is plain data (see {@link freezeSections}); throws otherwise. */
function plainValues(value        , what        )            {
  const prototype          = getPrototypeOf(value);
  if (prototype !== null && prototype !== objectPrototype && !(prototype === arrayPrototype && isArray(value))) throw new ErrorOf(`${what} inherits from something other than a plain object`);
  const out            = [];
  for (const descriptor of values(getOwnPropertyDescriptors(value))) {
    if (hasOwn(descriptor, "get") || hasOwn(descriptor, "set")) throw new ErrorOf(`${what} has a getter or a setter, not plain data`);
    out.push(descriptor.value);
  }
  return out;
}

       function model(id        , def         )                                                                         {
  keep(id, def);
  return harden({ kind: "model", id, def });
}

       function extend(target        , def         )                                                                                 {
  keep(target, def);
  return harden({ kind: "extension", target, def });
}

/** The sections of the model file of `id` (a model or an extension of this module). */
       function definition(id        )                                                                                        {
  const def = mapGet(sections, id);
  if (def === undefined) throw new ErrorOf(`the bundle has no model file for ${id}`);
  return def                                                                                         ;
}

/** Every field chain method returns the chain again. */
// Handlers without a prototype: every trap they leave out would be read from Object.prototype.
const chain         = new Proxy(freeze({}), { __proto__: null, get: () => () => chain }                        );

       const f         = new Proxy(freeze({}), { __proto__: null, get: () => () => chain }                        );

       const me = harden({ user: { $ctx: "user" }, company: { $ctx: "company" }, companies: { $ctx: "companies" }, tenant: { $ctx: "tenant" } });

// Hardened with its methods: a frozen object whose `plus` is an open function would let a model file
// store on `today().plus` what a compute then reads (review of #119, round 3).
const day = harden({ $date: "today", plus: () => day, minus: () => day });

       function today()             {
  return day;
}

/** One frozen value each, made once: a call is no work. */
const ALWAYS = harden({ and: []            });
const NEVER = harden({ or: []            });

       function always()                                     {
  return ALWAYS;
}

       function never()                                    {
  return NEVER;
}
return __znHardener()({ BUNDLED, always, definition, extend, f, me, model, never, today });
})();
const { f, model } = __znRuntime;
const __znRecords = (() => {// Write per record, run per batch (decisions 4 "Module authoring"): the loops the generated glue of a
// logic bundle calls. A section function takes one record; these functions call it over the whole batch
// inside one sandbox call and turn the results into the column, violation and write-set contract of
// decisions 2.1 and 2.2.
//
// Records are instances of a class built once per call site from its shape (the paths `uses` declares,
// with their kinds): prototype getters over the batch columns, no Proxy, nothing copied until a field is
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

                                                                                                                               
                                                
                                                     
const hardener = __znHardener;         

/** The kinds of decisions 2.1; `file` never reaches logic. */
                  
                                                                                              
                                                                                    

/** One field of a shape: its kind, the fields loaded through it, and how an action may write it. */
                      
                   
                                                                             
                     
                                                                                                           
                    
                                        
                      
                                                                     
                        
     
                                                                                                     
                                                                                      
     
                                 
 

/** The fields a call loads or may write, by name. */
                        
                                
 

/** What formulas use of the decimal library, passed in by the glue (`@znova/sdk/decimal`). */
                          
                                   
                                     
                                       
                                          
                                          
                                                                          
                                                                          
                                                                 
                                               
 

/**
 * A formula operand: a field's text, unparsed until an operation takes it (so text no operation reaches
 * is never checked: an operation with an operand without a value has none, whatever the other holds), a
 * parsed value, or null for none.
 */
                                      

                                                      

const CODE_WRITE = "ZN-M055";
const CODE_MAIL = "ZN-M108";
const CODE_READ = "ZN-M052";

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
const { freeze, hasOwn, entries, keys } = Object;
/**
 * A property descriptor without a prototype (`{ __proto__: null, get }`): defining a property reads its
 * `get`, `set`, `value`, `writable`, `enumerable` and `configurable` through the prototype chain, so a
 * descriptor with Object.prototype would take whatever module code put there.
 */
                                           
                           
 
const defineProperty = Object.defineProperty                                                           ;
const { isArray } = Array;
const { isSafeInteger, isInteger } = Number;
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
function uncurry                           (method                            )                             {
  return bindOf.call(callOf, method)                              ;
}
const weakGet = uncurry(WeakMap.prototype.get)                                                                       ;
const weakSet = uncurry(WeakMap.prototype.set)                                                                                 ;
const mapGet = uncurry(Map.prototype.get)                                                   ;
const mapSet = uncurry(Map.prototype.set)                                                         ;
const push = uncurry(Array.prototype.push)                                     ;
const indexOf = uncurry(String.prototype.indexOf)                                                           ;
const slice = uncurry(String.prototype.slice)                                                         ;
const exec = uncurry(RegExp.prototype.exec)                                                        ;
const setAdd = uncurry(Set.prototype.add)                                       ;
const setHas = uncurry(Set.prototype.has)                                                ;
const splice = uncurry(Array.prototype.splice)                                                       ;
const charCodeAt = uncurry(String.prototype.charCodeAt)                                        ;
const ErrorOf = Error;
const TypeErrorOf = TypeError;
const StringOf = String;
const NumberOf = Number;
const ProxyOf = Proxy;
/** Freezes a graph all the way down (`harden.ts`), with the built-ins captured above. */
const harden = hardener();

/** One batch level as rows see it: columns and validity. */
                 
                          
                                                  
                                                       
 

function valid(bits                        , i        )          {
  return bits === undefined || (((bits[i >> 3] ?? 0) >> (i & 7)) & 1) === 1;
}

function fail(code        , message        )        {
  return new ErrorOf(`${code}: ${message}`);
}

// ── Rows ──

// A record's frame and row, and a draft's recorder and own writes, are private fields of these two classes,
// never properties: a property would be readable by module code (`row.r.ops` is the write set), assigning
// it would run a setter module code put on `Object.prototype` (a forged frame), and a field named `f`,
// `i`, `r` or `o` would collide with it. The readers are taken in the static blocks and live only here.
let frameOf                                ;
let rowOf                                 ;
let relationsOf                                                  ;
let recorderOf                                 ;
let writtenOf                                                ;

/** What every record instance holds: the batch level it reads and its row there. */
class RecordBase {
           #f       ;
           #i        ;
  /** The related records read through each relation, by field: kept here, so the record stays frozen. */
           #rel = { __proto__: null }                                      ;
  constructor(frame       , i        ) {
    this.#f = frame;
    this.#i = i;
  }
  static {
    frameOf = (record) => record.#f;
    rowOf = (record) => record.#i;
    relationsOf = (record) => record.#rel;
  }
}

/** What every action draft holds besides: the run's recorder and what the action wrote (read your writes). */
class DraftBase extends RecordBase {
           #r          ;
           #o                          = {};
  constructor(frame       , i        , rec          ) {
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

                       
                                                      
/** Row classes by shape, then by the model's fields the shape leaves out (`NONE` when not given). */
const classes = new WeakMapOf                                             ();
const idOnly        = freeze({});
const NONE                    = freeze([]);

/** Compiled formulas, by formula and decimal library. */
const formulas = new WeakMapOf                                                                                ();

/** The getter of one field, specialised by kind. */
function getter(name        , col     )                          {
  // Own keys only: a key the glue left out must not be read from a patched Object.prototype.
  const sub = hasOwn(col, "s") ? col.s : undefined;
  const absent = hasOwn(col, "a") ? (col.a ?? NONE) : NONE;
  switch (col.k) {
    case "bool":
      return function (          ) {
        const f = frameOf(this);
        const i = rowOf(this);
        const c = f.cols[name]              ;
        return valid(f.valid[name], i) ? c[i] === 1 : null;
      };
    case "int":
    case "date":
    case "datetime":
      return function (          ) {
        const f = frameOf(this);
        const i = rowOf(this);
        const c = f.cols[name]                                             ;
        return valid(f.valid[name], i) ? (c[i] ?? null) : null;
      };
    case "json":
      return function (          ) {
        const text = (frameOf(this).cols[name]              )[rowOf(this)];
        return text == null ? null : (parseJson(text)           );
      };
    case "ref":
      if (sub === undefined) {
        const Handle = handleClass(absent);
        return function (          ) {
          const f = frameOf(this);
          const i = rowOf(this);
          const c = f.cols[name]                 ;
          return valid(f.valid[name], i) ? handle(c, c[i] ?? 0n, Handle) : null;
        };
      }
      return relation(name, sub, true, true, absent);
    case "ref_many":
    case "children":
      // A child belongs to one parent, so only ref_many can name a record twice.
      return relation(name, sub ?? idOnly, false, col.k === "ref_many", absent);
    default:
      return function (          ) {
        const v = (frameOf(this).cols[name]              )[rowOf(this)];
        return v ?? null;
      };
  }
}

/** Identity maps of one call: per column (a batch level), the object of each id read through it. */
const identities = new WeakMapOf                             ();

/** The one object of `id` among the records read through `at` (a column or a nested batch). */
function identity                  (at        , id        , make         )    {
  let known = weakGet(identities, at);
  if (known === undefined) {
    known = new MapOf();
    weakSet(identities, at, known);
  }
  const found = mapGet(known, id);
  if (found !== undefined) return found     ;
  const made = make();
  mapSet(known, id, made);
  return made;
}

/** A related record known only by id: one object per id read through column `at`. */
function handle(at        , id        , Handle             )                          {
  return identity(at, id, () => new Handle(id));
}

/** The rows of a nested batch owned by row `i`: one (or null) for a `ref`, a list otherwise. */
function relation(name        , shape       , single         , shared         , absent                   )                          {
  const Row = rowClass(shape, absent);
  return function (          ) {
    const known = relationsOf(this);
    if (hasOwn(known, name)) return known[name];
    const i = rowOf(this);
    const nested = frameOf(this).cols[name]          ;
    const from = nested.offsets[i] ?? 0;
    const to = nested.offsets[i + 1] ?? 0;
    const ids = shared ? (nested.cols["id"]                             ) : undefined;
    const rows         = [];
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
       function rowClass(shape       , absent                    = NONE)           {
  let byAbsent = weakGet(classes, shape);
  if (byAbsent === undefined) {
    byAbsent = new WeakMapOf();
    weakSet(classes, shape, byAbsent);
  }
  const found = weakGet(byAbsent, absent);
  if (found !== undefined) return found;
  const Row           = class extends RecordBase {
    // Written out: a default derived constructor may spread its arguments through the array iterator.
    constructor(frame       , i        ) {
      super(frame, i);
      // Frozen: module code cannot add a property to a record (its state is in private fields).
      freeze(this);
    }
  };
  const proto = Row.prototype          ;
  defineProperty(proto, "id", { __proto__: null, get: idGetter });
  const fields = entries(shape);
  for (let i = 0; i < fields.length; i += 1) {
    // By index, never destructured: `[name, col] = ...` would call the realm's array iterator, which module
    // code could replace to rename a field of a shape cached for every later formula.
    const field = fields[i];
    const name = field?.[0] ?? "";
    const col      = field?.[1] ?? { k: "string" };
    defineProperty(proto, name, { __proto__: null, get: getter(name, col) });
  }
  for (let i = 0; i < absent.length; i += 1) {
    const name = absent[i] ?? "";
    if (hasOwn(shape, name)) continue;
    defineProperty(proto, name, {
      __proto__: null,
      get() {
        throw fail(CODE_READ, `${name} is read but not declared in uses`);
      },
    });
  }
  harden(Row);
  weakSet(byAbsent, absent, Row);
  return Row;
}

function idGetter(          )         {
  return recordId(this);
}

/** The id of `record`, from its frame (never from a property module code could shadow). */
function recordId(record      )         {
  const ids = frameOf(record).cols["id"]                             ;
  if (ids === undefined) throw fail(CODE_READ, "this record has no id yet (it is being created)");
  return ids[rowOf(record)] ?? 0n;
}

/** The context of defaults, checks and actions; computes get none (decisions 2.1). */
function callCtx(params        )                          {
  return { now: params.now, today: params.today, tz: params.tz, user: params.user, company: params.company, companies: params.companies };
}

// ── Values out ──

/** Values a compute or default returns, as the column of `col`'s kind. */
function columnOf(name        , col     , values                    )                {
  const n = values.length;
  const bits = new Uint8ArrayOf((n + 7) >> 3);
  let nulls = false;
  const mark = (i        )       => {
    bits[i >> 3] = (bits[i >> 3] ?? 0) | (1 << (i & 7));
  };
  const typed =                                                                   (out   , put                                 )                => {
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
        out[i] = idOf(v, name);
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
        if (typeof v !== "number" || !isInteger(v)) throw new TypeErrorOf(`${name}: expected days since 1970-01-01, got ${StringOf(v)}`);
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
      const out                    = new ArrayOf               (n);
      for (let i = 0; i < n; i += 1) {
        const v = values[i];
        out[i] = v === null || v === undefined ? null : stringify(v);
      }
      return { cols: { [name]: out } };
    }
    case "ref_many":
    case "children":
      throw new TypeErrorOf(`${name}: a ${col.k} field cannot be computed`);
    default: {
      const out                    = new ArrayOf               (n);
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
function idOf(v         , name        )         {
  if (typeof v === "bigint") return v;
  if (typeof v === "number" && isSafeInteger(v)) return BigIntOf(v);
  if (typeof v === "string" && exec(DIGITS, v) !== null) return BigIntOf(v);
  if (typeof v === "object" && v !== null && "id" in v) return idOf((v                   ).id, name);
  throw new TypeErrorOf(`${name}: expected a record or an id, got ${typeof v}`);
}

// ── Computes, defaults, formulas ──

/** `computes.<field>.get` over the batch. */
       function compute(get                           , name        , out     , shape       , batch       , absent                    )                {
  const Row = rowClass(shape, absent);
  const values            = new ArrayOf         (batch.length);
  for (let i = 0; i < batch.length; i += 1) values[i] = get(new Row(batch, i));
  return columnOf(name, out, values);
}

/** `defaults.<field>.get`, once per new record. */
       function defaults(get                           , name        , out     , batch       , params        )                {
  const ctx = freeze(callCtx(params));
  const values            = new ArrayOf         (batch.length);
  for (let i = 0; i < batch.length; i += 1) values[i] = get(ctx);
  return columnOf(name, out, values);
}

/**
 * A formula over the batch, with no module code (`formula.ts`): compiled once (`compileFormula`, kept per
 * formula like the record class per shape), never for a batch without rows.
 */
       function formula(ast             , name        , out     , shape       , batch       , dec         )                {
  const values                    = new ArrayOf               (batch.length);
  if (batch.length > 0) {
    const Row = rowClass(shape);
    const run = compiled(ast, dec);
    for (let i = 0; i < batch.length; i += 1) values[i] = run(new Row(batch, i)                                      );
  }
  return columnOf(name, out, values);
}

/** The value of `ast` for one record (`compileFormula` for a single use). */
       function evaluate(ast             , row                         , dec         )                {
  return compileFormula(ast, dec)(row);
}

function decimalOf(v         )          {
  if (v === null || v === undefined) return null;
  if (typeof v === "string") return v;
  if (typeof v === "bigint") return { units: v, scale: 0 };
  throw new TypeErrorOf(`a formula operand is ${typeof v}, not a number`);
}

// ── Checks ──

/** `checks.<name>.test` over the batch: `false` fails with `message`, a string fails with that text. */
       function check(test                                         , message        , field                    , shape       , batch       , params        , absent                    )              {
  const Row = rowClass(shape, absent);
  const ctx = freeze(callCtx(params));
  const out              = [];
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
       function checkBatch(run                                                     , message        , field                    , shape       , batch       , params        , absent                    )              {
  const Row = rowClass(shape, absent);
  const rows         = [];
  for (let i = 0; i < batch.length; i += 1) push(rows, new Row(batch, i));
  const failures = run(freeze(rows), freeze(callCtx(params)));
  if (!isArray(failures)) throw new TypeErrorOf("a batch check returns a list of failures");
  const list = failures                                                           ;
  const out              = [];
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
                         
                         
                       
 

/**
 * A created record's handle and the run that created it (its recorder's `run` token, never the recorder:
 * a handle module code keeps must not keep a past run's write set alive).
 */
                        
                       
                                 
 

/**
 * Every object that stands for a record a run created, to its entry: the handle itself (`ctx.create`,
 * `children.add`) and the row `children.add` puts in the list. Kept out of the objects' own keys, so a
 * field named `model` or `tmp` reads as the field and a plain object with those keys is no handle; the
 * run is kept with it because every run numbers its labels from `new1`, so a handle kept from one run
 * would otherwise name another run's record.
 */
const createdOf = new WeakMapOf                      ();

/** What one action call records. */
class Recorder {
           ops            = [];
           messages           = [];
  /** This run, as `createdOf` names it. */
           run         = freeze({ __proto__: null });
          labels = 0;
  /** Index of the update op of each batch record, by id. */
                   updates = new MapOf                ();

           model        ;
  /** The action's `writes`, when it declares them: the only fields of its records it may set. */
                   writes                                 ;
  /** The action's `sends`: the only mails `ctx.after.mail` may send. */
                   sends                                 ;
  /** The glue's lists of `writes` and `sends` as given, for the error texts. */
                   writesList                   ;
                   sendsList                   ;

  constructor(model        , writes                    , sends                    ) {
    this.model = model;
    this.writes = writes === undefined ? undefined : setOf(writes);
    this.sends = sends === undefined ? undefined : setOf(sends);
    this.writesList = writes ?? NONE;
    this.sendsList = sends ?? NONE;
  }

  /** Refuses a change to field `name` of the batch's records that the action's `writes` leaves out. */
  allow(name        )       {
    if (this.writes !== undefined && !setHas(this.writes, name)) {
      throw fail(CODE_WRITE, `${name} is changed but not declared in the action's writes (${listText(this.writesList)})`);
    }
  }

  update(id        , name        , value         )       {
    this.allow(name);
    const key = StringOf(id);
    let at = mapGet(this.updates, key);
    if (at === undefined) {
      at = this.ops.length;
      push(this.ops, { op: "update", model: this.model, id: key, values: {} });
      mapSet(this.updates, key, at);
    }
    put((this.ops[at]                                       ).values, name, value);
  }

  create(model        , values                         )                {
    this.labels += 1;
    const tmp = `new${StringOf(this.labels)}`;
    push(this.ops, { op: "create", model, tmp, values });
    const handle                = freeze({ model, tmp });
    weakSet(createdOf, handle, { run: this.run, handle });
    return handle;
  }

  remove(model        , target                                         )       {
    const handle = createdHandle(target, this);
    if (handle !== undefined) {
      push(this.ops, { op: "delete", model: handle.model, id: { tmp: handle.tmp } });
      return;
    }
    // Checked once, like a child list's remove: a string, a number or a getter in module code is not taken as it is.
    push(this.ops, { op: "delete", model, id: StringOf(idOf(target, "remove")) });
  }

  /** `ctx.after.mail(id, record, options)`: a `send_mail` op, checked as the server checks it (ZN-M108). */
  sendMail(id         , record         , options         )       {
    const bad = (why        )        => {
      throw fail(CODE_MAIL, `ctx.after.mail: ${why}`);
    };
    if (typeof id !== "string") return bad("give the mail id as a string, e.g. \"sales:quote_sent\"");
    if (this.sends === undefined || !setHas(this.sends, id)) return bad(`${id} is not in the action's sends (${listText(this.sendsList)})`);
    let target         ;
    if (typeof record === "bigint") target = encode(record, undefined, "record", this);
    else if (typeof record === "object" && record !== null) {
      const entry = createdEntry(record);
      if (entry !== undefined) {
        if (entry.run !== this.run) return bad(`the created record ${entry.handle.tmp} is not part of this run`);
        target = { tmp: entry.handle.tmp };
      } else if ("id" in record) {
        // Read once: a getter in module code could answer the check with a bigint and the encode with another value.
        const recordId          = (record                   ).id;
        if (typeof recordId === "bigint") target = encode(recordId, undefined, "record", this);
      }
    }
    if (target === undefined) return bad("the record is a record of the batch, one this run created, or an id (bigint)");
    const op                                                                                                                              = { op: "send_mail", mail: id, record: target };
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
          const list           = [];
          for (let j = 0; j < value.length; j += 1) {
            const a          = value[j];
            if (typeof a !== "string" || !isAddress(a)) return bad(`${key} is a list of mail addresses`);
            push(list, a);
          }
          extra += list.length;
          // Defined, never assigned: a setter module code put on Object.prototype would take the list.
          put(op                           , key, list);
        } else if (key === "key") {
          if (typeof value !== "string" || !isMailKey(value)) return bad(`key must be 1 to ${MAX_MAIL_KEY} visible characters, with no space or control character`);
          put(op                           , "key", value);
        } else if (key === "at") {
          if (typeof value !== "number" || !isSafeInteger(value) || value < 0) return bad("at is epoch milliseconds, a non-negative safe integer");
          put(op                           , "at", value);
        } else {
          return bad(`unknown option ${stringify(key)}: use to, cc, bcc, key or at`);
        }
      }
      if (extra > MAX_MAIL_EXTRA) return bad(`${extra} extra addresses, over the ${MAX_MAIL_EXTRA} one send may add`);
    }
    push(this.ops, op           );
  }

  result()           {
    return this.messages.length === 0 ? { ops: this.ops } : { ops: this.ops, messages: this.messages };
  }
}

/** Most extra addresses one `send_mail` op adds, `to`, `cc` and `bcc` together (zn-runtime `MAX_MAIL_EXTRA`). */
       const MAX_MAIL_EXTRA = 50;
/** Longest idempotency key of a `send_mail` op, in characters (zn-runtime `MAX_MAIL_KEY`). */
       const MAX_MAIL_KEY = 200;
/** Longest address, in bytes (zn-runtime `MAX_ADDRESS`). */
       const MAX_ADDRESS = 254;

/** A `send_mail` key as zn-runtime accepts it: visible characters only (no control, format or white space character). */
       function isMailKey(s        )          {
  return s !== "" && codePoints(s) <= MAX_MAIL_KEY && exec(NOT_IN_KEY, s) === null;
}

/** A plausible mail address, as zn-runtime's `is_address` accepts it. */
       function isAddress(s        )          {
  const at = indexOf(s, "@");
  if (at < 0) return false;
  const local = slice(s, 0, at);
  const domain = slice(s, at + 1);
  const plain = (part        )          => part !== "" && exec(NOT_IN_ADDRESS, part) === null;
  return utf8Length(s) <= MAX_ADDRESS && plain(local) && plain(domain) && indexOf(domain, ".") >= 0 && domain[0] !== "." && domain[domain.length - 1] !== "." && indexOf(domain, "..") < 0;
}

/** Not in a mail key: a control, format or white space character. */
const NOT_IN_KEY = /[\p{Cc}\p{Cf}\s]/u;
/** Not in either part of an address: a control, format or white space character, a lone surrogate, or a special a header would need quoted. */
const NOT_IN_ADDRESS = /[\p{Cc}\p{Cf}\p{Cs}\s<>"@,;:()[\]\\]/u;

/** UTF-8 length of `s` in bytes (the logic engine has no TextEncoder), read by index: a lone surrogate counts 3, as its code point. */
function utf8Length(s        )         {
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

/** A value as a write set holds it (decisions 2.1, the "In JSON" column). */
function encode(v         , col                 , name        , rec          )          {
  if (v === undefined) throw fail(CODE_WRITE, `${name} was given undefined; write null to clear it`);
  if (v === null) return null;
  if (typeof v === "bigint") return isSafeInteger(NumberOf(v)) ? NumberOf(v) : StringOf(v);
  if (col?.k === "json") return v;
  if (col?.k === "ref_many") {
    if (!isArray(v)) throw fail(CODE_WRITE, `${name} is a list of records`);
    const list = v             ;
    const out            = [];
    for (let i = 0; i < list.length; i += 1) push(out, encode(list[i], REF, name, rec));
    return out;
  }
  if (typeof v === "object") {
    const handle = createdHandle(v, rec);
    if (handle !== undefined) return { tmp: handle.tmp };
    if ("id" in v) return encode((v                   ).id, undefined, name, rec);
    throw fail(CODE_WRITE, `${name} was given an object; give a value, a record or an id`);
  }
  return v;
}

function values(input         , shape                   , what        , rec          )                          {
  if (typeof input !== "object" || input === null) throw fail(CODE_WRITE, `${what} takes an object of field values`);
  const out                          = {};
  const given = entries(input);
  for (let i = 0; i < given.length; i += 1) {
    const pair = given[i];
    const name = pair?.[0] ?? "";
    const col = shape !== undefined && hasOwn(shape, name) ? shape[name] : undefined;
    if (shape !== undefined && (col === undefined || !writable(col))) throw fail(CODE_WRITE, `${what}: ${name} is not a writable field`);
    // Defined, never assigned: a key named `__proto__` stays a key, and no setter on Object.prototype runs.
    put(out, name, encode(pair?.[1], col, name, rec));
  }
  return out;
}

                                                                            
const drafts = new WeakMapOf                                   ();

/**
 * The record class of an action: getters over `reads` (the loaded paths), setters for every writable
 * field of `fields` (the model's own), recording into the run's write set.
 */
function draftClass(reads       , fields       )             {
  let byFields = weakGet(drafts, reads);
  if (byFields === undefined) {
    byFields = new WeakMapOf();
    weakSet(drafts, reads, byFields);
  }
  const found = weakGet(byFields, fields);
  if (found !== undefined) return found;
  const Draft             = class extends DraftBase {
    // Written out, as in `rowClass`.
    constructor(frame       , i        , rec          ) {
      super(frame, i, rec);
      freeze(this);
    }
  };
  const proto = Draft.prototype          ;
  defineProperty(proto, "id", { __proto__: null, get: idGetter });
  // Shapes are walked by index, never iterated (`rowClass`).
  const own = entries(fields);
  for (let at = 0; at < own.length; at += 1) {
    const field = own[at];
    const name = field?.[0] ?? "";
    const col      = field?.[1] ?? { k: "string" };
    const loaded = hasOwn(reads, name) ? reads[name] : undefined;
    const base = loaded === undefined ? undefined : getter(name, loaded);
    if (col.k === "children" || col.k === "ref_many") {
      defineProperty(proto, name, {
        __proto__: null,
        get(               ) {
          const rows = base === undefined ? [] : (reflectApply(base, this, [])                      );
          const list = col.k === "children" ? childList(this, name, col, rows) : refList(this, name, col, rows, base !== undefined);
          return base === undefined ? unloaded(list, name) : list;
        },
        set() {
          throw fail(CODE_WRITE, `${name} is a ${col.k} field: change it with ${col.k === "children" ? ".add() and .remove()" : ".add(), .remove() and .set()"}`);
        },
      });
      continue;
    }
    defineProperty(proto, name, {
      __proto__: null,
      get(               ) {
        const own = writtenOf(this);
        if (hasOwn(own, name)) return own[name];
        if (base === undefined) throw fail(CODE_READ, `${name} is read but not declared in uses`);
        return reflectApply(base, this, []);
      },
      set(                 value         ) {
        if (!writable(col)) throw fail(CODE_WRITE, `${name} is computed`);
        const rec = recorderOf(this);
        const json = encode(value, col, name, rec);
        put(writtenOf(this), name, value);
        rec.update(recordId(this), name, json);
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
    value(                               input         ) {
      if (typeof input !== "object" || input === null) throw fail(CODE_WRITE, "set() takes an object of field values");
      const given = entries(input);
      for (let i = 0; i < given.length; i += 1) {
        const pair = given[i];
        const name = pair?.[0] ?? "";
        if (!hasOwn(fields, name)) throw fail(CODE_WRITE, `set(): ${name} is not a field of the model`);
        this[name] = pair?.[1];
      }
    },
  });
  harden(Draft);
  weakSet(byFields, fields, Draft);
  return Draft;
}

/** What `add` and `remove` changed on one `children` field of a draft, so later reads see it. */
                        
                           
                                
 

/**
 * A draft's `children` list: the loaded rows less those `remove` took, then those `add` gave (each the
 * values it was given, standing for the created record through `createdOf`; `add` returns the handle).
 * Each read is a fresh frozen list.
 */
function childList(parent           , name        , col     , rows                    )                     {
  const key = `\u0000${name}`;
  const own = writtenOf(parent);
  const rec = recorderOf(parent);
  const changes = (hasOwn(own, key) ? (own[key]                ) : undefined) ?? { added: [], removed: new SetOf        () };
  put(own, key, changes);
  const list            = [];
  for (let i = 0; i < rows.length; i += 1) {
    const row = rows[i];
    // A row of the loaded batch always has an id: one without is refused, not left in the list.
    if (!setHas(changes.removed, idOf(row, `${name} row`))) push(list, row);
  }
  for (let i = 0; i < changes.added.length; i += 1) push(list, changes.added[i]);
  const target = hasOwn(col, "t") ? (col.t ?? "") : "";
  const inverse = hasOwn(col, "inv") ? (col.inv ?? "") : "";
  defineProperty(list, "add", {
    __proto__: null,
    value(input         ) {
      const given = values(input, undefined, `${name}.add()`, rec);
      if (hasOwn(given, inverse)) throw fail(CODE_WRITE, `${name}.add(): ${inverse} is set by the parent`);
      rec.allow(name);
      put(given, inverse, encode(recordId(parent), undefined, inverse, rec));
      const created = rec.create(target, given);
      const row = freeze({ ...(input          ) });
      weakSet(createdOf, row, { run: rec.run, handle: created });
      push(changes.added, row);
      return created;
    },
  });
  defineProperty(list, "remove", {
    __proto__: null,
    value(row                                         ) {
      rec.allow(name);
      const handle = createdHandle(row, rec);
      if (handle !== undefined) {
        rec.remove(target, handle);
        let at = -1;
        for (let i = 0; i < changes.added.length && at < 0; i += 1) if (createdEntry(changes.added[i])?.handle === handle) at = i;
        if (at >= 0) splice(changes.added, at, 1);
      } else {
        // Read once: a getter in module code could delete one id and hide another from the list.
        const id = idOf(row, `${name}.remove()`);
        rec.remove(target, { id });
        setAdd(changes.removed, id);
      }
    },
  });
  return freeze(list);
}

function refList(parent           , name        , col     , rows                    , loaded         )                     {
  const list = copyOf(rows);
  const own = writtenOf(parent);
  const current = ()            => {
    if (hasOwn(own, name)) return own[name]             ;
    if (!loaded) throw fail(CODE_READ, `${name} is changed by add/remove but not declared in uses`);
    return copyOf(rows);
  };
  const write = (next           )       => {
    put(own, name, next);
    const rec = recorderOf(parent);
    rec.update(recordId(parent), name, encode(next, col, name, rec));
  };
  const key = (v         )         => StringOf(idOf(v, name));
  defineProperty(list, "add", {
    __proto__: null,
    value(row         ) {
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
    value(row         ) {
      const now = current();
      const gone = key(row);
      const next            = [];
      for (let i = 0; i < now.length; i += 1) if (key(now[i]) !== gone) push(next, now[i]);
      write(next);
    },
  });
  defineProperty(list, "set", {
    __proto__: null,
    value(rows2                    ) {
      if (!isArray(rows2)) throw fail(CODE_WRITE, `${name} is a list of records`);
      write(copyOf(rows2));
    },
  });
  return freeze(list);
}

function actionCtx(params        , rec          )                          {
  return freeze({
    ...callCtx(params),
    args: params.args ?? {},
    create(model         , input         ) {
      if (typeof model !== "string") throw fail(CODE_WRITE, "ctx.create(model, values) takes a model id");
      return rec.create(model, values(input, undefined, `ctx.create(${model})`, rec));
    },
    delete(row                                         ) {
      rec.remove(rec.model, row);
    },
    message(text         ) {
      if (typeof text !== "string") throw fail(CODE_WRITE, "ctx.message takes text");
      push(rec.messages, text);
    },
    after: freeze({
      mail(id         , record         , options          ) {
        rec.sendMail(id, record, options);
      },
      job() {
        throw fail("ZN-M053", "ctx.after.job effects are declared but not run yet: they need the jobs outbox");
      },
    }),
  });
}

/** `actions.<name>.run` per record (or `.batch` over all of them); the write set of the run. */
       function action(
  run                                          ,
  batchForm         ,
  model        ,
  reads       ,
  fields       ,
  batch       ,
  params        ,
  writes                    ,
  sends                    ,
)           {
  const rec = new Recorder(model, writes, sends);
  const Draft = draftClass(reads, fields);
  const ctx = actionCtx(params, rec);
  if (batchForm) {
    const rows         = [];
    for (let i = 0; i < batch.length; i += 1) push(rows, new Draft(batch, i, rec));
    run(freeze(rows), ctx);
  } else {
    for (let i = 0; i < batch.length; i += 1) run(new Draft(batch, i, rec), ctx);
  }
  return rec.result();
}

/** `suggest.<field>.get` per record: the proposed values of each (held for the frontend). */
       function suggest(get                           , shape       , batch       , absent                    )            {
  const Row = rowClass(shape, absent);
  const out            = [];
  for (let i = 0; i < batch.length; i += 1) push(out, get(new Row(batch, i)));
  return out;
}

// ── Handles (ZN-M052 one hop away) ──

                                                               
const handleClasses = new WeakMapOf                                ();

/**
 * The class of a related record loaded by id only (`uses: (o) => [o.customer]`): an own `id`, and a
 * getter throwing ZN-M052 for each of the target's fields in `absent`, so `o.customer.blocked` throws
 * instead of giving `undefined`.
 */
function handleClass(absent                   )              {
  const found = weakGet(handleClasses, absent);
  if (found !== undefined) return found;
  const Handle = function (              id        ) {
    // Defined, never assigned: a setter on Object.prototype named `id` would take it.
    defineProperty(this, "id", { __proto__: null, value: id, enumerable: true });
    freeze(this);
  }                          ;
  const proto = Handle.prototype          ;
  for (let i = 0; i < absent.length; i += 1) {
    const name = absent[i] ?? "";
    if (name === "id") continue;
    defineProperty(proto, name, {
      __proto__: null,
      get() {
        throw fail(CODE_READ, `${name} is read but not declared in uses (only the id of this related record is)`);
      },
    });
  }
  harden(Handle);
  weakSet(handleClasses, absent, Handle);
  return Handle;
}

/**
 * A draft's `children` or `ref_many` list its `uses` does not declare: anything but `add`, `remove` and
 * `set` (its length, its rows, iterating) throws ZN-M052, never an empty list a check would pass on.
 * `children` `add` and `remove` need no read; `ref_many` `add` and `remove` start from the current list,
 * so they throw unless `set` ran first (`refList`).
 */
function unloaded(list                    , name        )                     {
  // A handler without a prototype: every trap it leaves out would be read from Object.prototype.
  const handler = {
    __proto__: null,
    get(target                    , key             )          {
      if (key === "add" || key === "remove" || key === "set") return reflectGet(target, key)           ;
      throw fail(CODE_READ, `${name} is read but not declared in uses`);
    },
  }                                    ;
  return new ProxyOf(list, handler);
}

/** The entry of the created record `v` stands for (`createdOf`), if it stands for one. */
function createdEntry(v         )                           {
  return typeof v === "object" && v !== null ? weakGet(createdOf, v) : undefined;
}

/**
 * The handle of the record run `rec` created that `v` stands for, if it stands for one; a record another
 * run created is refused, never matched by its label.
 */
function createdHandle(v         , rec          )                            {
  const entry = createdEntry(v);
  if (entry === undefined) return undefined;
  if (entry.run !== rec.run) throw fail(CODE_WRITE, `the created record ${entry.handle.tmp} is not part of this run`);
  return entry.handle;
}

// ── Formulas compiled once ──

function compiled(ast             , dec         )                                                  {
  let byDec = weakGet(formulas, ast);
  if (byDec === undefined) {
    byDec = new WeakMapOf();
    weakSet(formulas, ast, byDec);
  }
  let run = weakGet(byDec, dec);
  if (run === undefined) {
    run = compileFormula(ast, dec);
    weakSet(byDec, dec, run);
  }
  return run;
}

/**
 * `ast` as one function of a record: each node a closure made once, paths split once, literals parsed
 * once; values between nodes stay parsed (`Parsed`) and only the result is formatted. A field or literal
 * alone is its text as read; null when an operand has none or a division is by zero.
 */
       function compileFormula(ast             , dec         )                                                  {
  if (holds(ast, "value")) {
    const text = ast.value;
    return () => text;
  }
  const run = compileNode(ast, dec);
  return (row) => {
    const v = run(row);
    return v === null || typeof v === "string" ? v : dec.formatDecimal(v);
  };
}

/**
 * An operand with a value, parsed: the one place an operand's text is parsed. Anything but a parsed value
 * goes to the parser, so a malformed literal (a number, say) throws its error.
 */
function parsed(v                 , dec         )         {
  return typeof v === "object" ? v : dec.parseDecimal(v);
}

function walk(row                         , steps                   )          {
  let at          = row;
  for (let i = 0; i < steps.length; i += 1) {
    if (at === null || at === undefined) return null;
    at = (at                           )[steps[i] ?? ""];
  }
  return at;
}

function compileNode(ast             , dec         )       {
  if (holds(ast, "field")) {
    const steps = pathSteps(ast.field);
    return (row) => decimalOf(walk(row, steps));
  }
  if (holds(ast, "value")) {
    // A malformed literal stays text and throws only where an operation takes it.
    const value          = dec.isDecimal(ast.value) ? parsed(ast.value, dec) : ast.value;
    return () => value;
  }
  if (ast.op === "sum") {
    const steps = pathSteps(ast.path);
    const path = ast.path;
    const term = compileNode(ast.of, dec);
    return (row) => {
      const items = walk(row, steps);
      if (!isArray(items)) throw new TypeErrorOf(`${path} is not a list of records`);
      const present           = [];
      const list = items                             ;
      for (let i = 0; i < list.length; i += 1) {
        const v = term(list[i] ?? {});
        if (v !== null) push(present, parsed(v, dec));
      }
      return dec.sumParsed(present);
    };
  }
  if (ast.op === "round") {
    const x = compileNode(ast.args[0], dec);
    const { scale } = ast;
    const mode = modeOf(ast);
    return (row) => {
      const a = x(row);
      return a === null ? null : dec.roundParsed(parsed(a, dec), scale, mode);
    };
  }
  const x = compileNode(ast.args[0], dec);
  const y = compileNode(ast.args[1], dec);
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
      return (row) => {
        const a = x(row);
        const b = y(row);
        return a === null || b === null ? null : dec.mulParsed(parsed(a, dec), parsed(b, dec), scale, mode);
      };
    }
    default: {
      const { scale } = ast;
      const mode = modeOf(ast);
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
       function frozen   (data   )    {
  if (typeof data === "object" && data !== null) {
    const names = keys(data);
    for (let i = 0; i < names.length; i += 1) frozen((data                           )[names[i] ?? ""]);
    freeze(data);
  }
  return data;
}

/**
 * The glue's `__znS` from the JSON text the glue holds: parsed with the `JSON.parse` captured at load and
 * frozen all the way down (`frozen`). JSON, not an object literal in the bundle, so a key named
 * `__proto__` stays a key and never sets a prototype.
 */
       function frozenJson(text        )          {
  return frozen(parseJson(text)           );
}

/** The steps of a dotted path (`lines.amount`), split with the captured string methods only. */
function pathSteps(path        )           {
  const steps           = [];
  let from = 0;
  for (let dot = indexOf(path, "."); dot >= 0; dot = indexOf(path, ".", from)) {
    push(steps, slice(path, from, dot));
    from = dot + 1;
  }
  push(steps, slice(path, from));
  return steps;
}

/** A formula node's rounding mode, read from the node itself (never from a patched Object.prototype). */
function modeOf(ast             )           {
  return hasOwn(ast, "mode") && "mode" in ast ? (ast.mode ?? "half_up") : "half_up";
}

/** Whether the formula node `ast` has `key` of its own (`in` would also read a patched Object.prototype). */
function holds                                       (ast             , key   )                                                              {
  return hasOwn(ast, key);
}

/** The names of a list of the glue's data as a set, walked by index (`new Set(list)` calls the array iterator). */
function setOf(list                   )              {
  const set = new SetOf        ();
  for (let i = 0; i < list.length; i += 1) setAdd(set, list[i] ?? "");
  return set;
}

// ── Lists without the realm's methods ──

/** The kind `encode` gives each item of a `ref_many` value. */
const REF      = freeze({ k: "ref" });

/** A copy of `list`, read by index (`[...list]` calls the array iterator). */
function copyOf   (list              )      {
  const out      = [];
  for (let i = 0; i < list.length; i += 1) push(out, list[i]     );
  return out;
}

/** The position of `item` in `list`, or -1, compared with `===` (`list.indexOf` could be replaced). */
function positionOf(list                    , item         )         {
  for (let i = 0; i < list.length; i += 1) if (list[i] === item) return i;
  return -1;
}

/** `list` as `a, b, c` for an error text, or `none` (`list.join` could be replaced). */
function listText(list                   )         {
  let text = "";
  for (let i = 0; i < list.length; i += 1) text = i === 0 ? (list[i] ?? "") : `${text}, ${list[i] ?? ""}`;
  return text === "" ? "none" : text;
}

/** `target[key] = value` as an own data property: never a setter on the prototype chain, never `__proto__`. */
function put(target                         , key        , value         )       {
  defineProperty(target, key, { __proto__: null, value, writable: true, enumerable: true, configurable: true });
}

/** The number of code points in `s`, read by index (`[...s]` calls the string iterator). */
function codePoints(s        )         {
  let n = 0;
  for (let i = 0; i < s.length; i += 1) {
    const c = charCodeAt(s, i);
    if (c >= 0xd800 && c <= 0xdbff && i + 1 < s.length && charCodeAt(s, i + 1) >= 0xdc00 && charCodeAt(s, i + 1) <= 0xdfff) i += 1;
    n += 1;
  }
  return n;
}

/** Whether an action may write the field of `col`: its own `w` (a `w` on Object.prototype counts for nothing). */
function writable(col     )          {
  return hasOwn(col, "w") && col.w === true;
}
return __znHardener()({ MAX_ADDRESS, MAX_MAIL_EXTRA, MAX_MAIL_KEY, action, check, checkBatch, compileFormula, compute, defaults, evaluate, formula, frozen, frozenJson, isAddress, isMailKey, rowClass, suggest });
})();
// Checks the reference data models share. Plain functions: model files import them, tests call them.

/** Most digits after the decimal point amounts and quantities are rounded to. */
export const MAX_DECIMALS = 6n;

/** `true` when `decimals` is from 0 to 6, else the message saying it is not. */
export function decimalsInRange(decimals               )                {
  return decimals === null || (decimals >= 0n && decimals <= MAX_DECIMALS) ? true : `${decimals} decimals is outside 0 to ${MAX_DECIMALS}`;
}

// ── Logins in the form sign-in uses (SDK-12) ──

/**
 * Characters with the Unicode White_Space property, the set sign-in trims from both ends of a login
 * (`zn_auth::normalize_login`, Rust's `str::trim`). Spelled out rather than `String.prototype.trim`,
 * which also trims U+FEFF and keeps U+0085, so the two would disagree on those.
 */
const EDGE_SPACE = /^[\t\n\v\f\r \u0085\u00a0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000]+|[\t\n\v\f\r \u0085\u00a0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000]+$/gu;

/** A control character (general category Cc), which sign-in refuses anywhere in a login. */
const CONTROL = /\p{Cc}/u;

/**
 * A code point the engine's Unicode tables do not assign (Cn). Sign-in lower-cases with Rust's
 * tables, which may be a version newer: a character the engine does not know may lower-case there and
 * not here, so it is refused rather than guessed (`crates/zn-cli/tests/login_forms.rs` compares the
 * two over every scalar).
 */
const UNASSIGNED = /\p{Cn}/u;

/** `login` as sign-in looks it up: spaces trimmed from both ends, then lower case. */
export function signInForm(login        )         {
  return login.replace(EDGE_SPACE, "").toLowerCase();
}

/**
 * `true` when `login` is stored in the form sign-in looks it up, else the message saying why not. A
 * login kept in that form makes the unique index on it case-insensitive for sign-in: two logins
 * differing only in case or surrounding spaces can never both be stored.
 */
export function loginInSignInForm(login               )                {
  if (login === null) return true;
  if (CONTROL.test(login)) return "The login holds a control character";
  if (UNASSIGNED.test(login)) return "The login holds a character this version does not know yet";
  const form = signInForm(login);
  if (form === "") return "The login is empty";
  return form === login ? true : `Write the login as ${JSON.stringify(form)}: logins are lower case, without spaces at either end`;
}
                                      

export const Company = model("base:company", {
  label: "Company",
  help: "A legal entity that owns records; users work in one or more",
  display: "name",
  order: "name",

  fields: {
    name: f.string("Name").help("Registered name").pii(false).required().max(200),
    currency: f.ref("base:currency", "Currency").help("Currency the company keeps its books in").required(),
    country: f.ref("base:country", "Country").help("Country the company is registered in"),
    parent: f.ref("base:company", "Parent company").help("Company that holds this one, when it belongs to a group").onDelete("set_null"),
  },

  capabilities: { search: ["name"] },

  access: {
    can: { user: ["read"], admin: "all" },
    rules: {
      // The membership rules (member_companies and colleagues) name only user. Admin holds the same
      // rights with no grant rule of its own, and a role with the right and no grant rule sees every
      // row, so administrators reach every company and user of the tenant (decisions 7.1,
      // account-wide; never add admin to these rules).
      /** Users read the companies they are members of. */
      member_companies: { roles: ["user"], ops: ["read"], where: (c, me) => c.id.in(me.companies) },
    },
  },
});
                                      

const COUNTRY_CODE = /^[A-Z]{2}$/;

export const Country = model("base:country", {
  label: "Country",
  help: "A country or territory with an ISO 3166-1 code",
  display: "name",
  order: "name",

  fields: {
    code: f.string("ISO code").help("Two-letter ISO 3166-1 alpha-2 code, such as BE").pii(false).required().max(2),
    name: f.string("Name").help("Name of the country, such as Belgium").pii(false).required().max(100),
    currency: f.ref("base:currency", "Currency").help("Currency in general use there"),
  },

  capabilities: { search: ["code", "name"] },

  checks: {
    code_unique: { unique: ["code"], message: "This country already exists" },
    /** The ISO 3166-1 alpha-2 code is two capital letters. */
    code_format: {
      uses: (c) => [c.code],
      test: (c) => c.code === null || COUNTRY_CODE.test(c.code) || `${c.code} is not a two-letter ISO 3166-1 code such as BE`,
      field: "code",
      message: "The ISO code is two capital letters",
    },
  },

  access: {
    can: { user: ["read"], admin: "all" },
  },
});
                                      

                                                   

const CURRENCY_CODE = /^[A-Z]{3}$/;

export const Currency = model("base:currency", {
  label: "Currency",
  help: "A currency amounts are kept in",
  display: "code",
  order: "code",

  fields: {
    code: f.string("ISO code").help("Three-letter ISO 4217 code, such as EUR").pii(false).required().max(3),
    name: f.string("Name").help("Name of the currency, such as Euro").pii(false).required().max(100),
    symbol: f.string("Symbol").help("Sign shown beside amounts, such as €; the code is shown when it is empty").pii(false).max(8),
    decimals: f.int("Decimals").help("Digits after the decimal point amounts are rounded to (the ISO 4217 minor unit)").required().default(2),
    active: f.bool("Active").help("Offered when amounts are entered; inactive currencies stay on existing records").default(true),
  },

  capabilities: { search: ["code", "name"] },

  checks: {
    code_unique: { unique: ["code"], message: "This currency already exists" },
    /** The ISO 4217 code is three capital letters. */
    code_format: {
      uses: (c) => [c.code],
      test: (c) => c.code === null || CURRENCY_CODE.test(c.code) || `${c.code} is not a three-letter ISO 4217 code such as EUR`,
      field: "code",
      message: "The ISO code is three capital letters",
    },
    /** Amounts are rounded to 0 to 6 decimals: ISO 4217 minor units in use are 0 to 4, 6 leaves room for internal units. */
    decimals_range: { uses: (c) => [c.decimals], test: (c) => decimalsInRange(c.decimals), field: "decimals", message: "Decimals are from 0 to 6" },
  },

  access: {
    can: { user: ["read"], admin: "all" },
  },
});
                                      

/**
 * A BCP 47 tag in its canonical case: a language (2 to 3 letters, or 5 to 8 when registered), then an
 * optional script (`Latn`), region (`BR` or `419`) and variants. Extensions and private use are not
 * offered as interface languages.
 */
const LANGUAGE_TAG = /^(?:[a-z]{2,3}|[a-z]{5,8})(?:-[A-Z][a-z]{3})?(?:-(?:[A-Z]{2}|[0-9]{3}))?(?:-(?:[0-9a-z]{5,8}|[0-9][0-9a-z]{3}))*$/;

export const Language = model("base:language", {
  label: "Language",
  help: "A language the interface, documents and mail can be shown in",
  display: "name",
  order: "name",

  fields: {
    code: f.string("Code").help("BCP 47 language tag, such as en, fr or pt-BR").pii(false).required().max(35),
    name: f.string("Name").help("Name of the language in itself, such as Français").pii(false).required().max(100),
    active: f.bool("Active").help("Users may choose it").default(false),
    direction: f.enum("Direction", { ltr: "Left to right", rtl: "Right to left" }).help("Direction text is written in").required().default("ltr"),
  },

  capabilities: { search: ["code", "name"] },

  checks: {
    code_unique: { unique: ["code"], message: "This language already exists" },
    /** The code is a BCP 47 language tag such as en, pt-BR or sr-Latn. */
    code_format: {
      uses: (l) => [l.code],
      test: (l) => l.code === null || LANGUAGE_TAG.test(l.code) || `${l.code} is not a BCP 47 language tag such as en, pt-BR or sr-Latn`,
      field: "code",
      message: "The code is a BCP 47 language tag",
    },
  },

  access: {
    can: { user: ["read"], admin: "all" },
  },
});
                                      

export const Role = model("base:role", {
  label: "Role",
  help: "A set of rights a module declares, given to users",
  display: "label",
  order: "key",

  fields: {
    key: f.string("Key").help("Role id as the module declares it, such as sales:manager").pii(false).required().readonly().max(127),
    label: f.string("Label").help("Name of the role as users see it").pii(false).required().max(200),
    help: f.text("Help").help("What the role lets its users do").pii(false),
  },

  checks: {
    key_unique: { unique: ["key"], message: "Each role exists once" },
  },

  // Role records are created by the install step; administrators may only rename and describe them.
  access: {
    can: { user: ["read"], admin: ["read", "update"] },
  },
});
                                             
                                      

                                                   

export const Unit = model("base:unit", {
  label: "Unit of measure",
  help: "A unit quantities are counted or measured in, such as kg or hour",
  display: "name",
  order: "name",

  fields: {
    name: f.string("Name").help("Name of the unit, such as Kilogram").pii(false).required().max(100),
    symbol: f.string("Symbol").help("Short sign shown beside quantities, such as kg").pii(false).required().max(16),
    category: f.ref("base:unit_category", "Category").help("Kind of quantity the unit measures").required(),
    factor: f
      .decimal("Factor", 30, 12)
      .help("How many of the category's base unit one of this unit is: the base unit has 1, a kilometre 1000 metres")
      .required()
      .default("1"),
    decimals: f.int("Decimals").help("Digits after the decimal point quantities in this unit are rounded to").required().default(2),
    active: f.bool("Active").help("Offered when quantities are entered; inactive units stay on existing records").default(true),
    base: f.bool("Base unit").help("Marks the unit the category's factors count in; it is the base unit while its factor is 1").default(false),
    base_of: f.ref("base:unit_category", "Base unit of").help("The category this unit is the base unit of: marked base with the factor 1; each category has at most one").computed(),
  },

  computes: {
    /**
     * The category of its base unit and nothing for the others, so base_unique allows one base unit per
     * category while any number of other units leave it empty (unique indexes keep NULLS DISTINCT). A
     * unit marked base counts only while its factor is 1, so a category a tenant rebased (gram 1,
     * kilogram 1000) simply has no base unit when a release marks kilogram, instead of a refused
     * upgrade (decisions 4 "Base units").
     */
    base_of: {
      uses: (u) => [u.base, u.category, u.factor],
      get: (u) => (u.base === true && u.factor !== null && compare(u.factor, "1") === 0 ? u.category : null),
    },
  },

  capabilities: { search: ["name", "symbol"] },

  checks: {
    name_unique: { unique: ["category", "name"], message: "The category already has a unit with this name" },
    /** Converting through a factor of zero or below would lose or flip every quantity. */
    factor_positive: {
      uses: (u) => [u.factor],
      test: (u) => u.factor === null || compare(u.factor, "0") > 0 || `The factor ${u.factor} is not above zero`,
      field: "factor",
      message: "The factor is above zero",
    },
    /** Quantities are rounded to 0 to 6 decimals. */
    decimals_range: { uses: (u) => [u.decimals], test: (u) => decimalsInRange(u.decimals), field: "decimals", message: "Decimals are from 0 to 6" },
    /** At most one base unit per category (decisions 4 "Base units"). */
    base_unique: { unique: ["base_of"], message: "The category already has a base unit" },
  },

  access: {
    can: { user: ["read"], admin: "all" },
  },
});
                                      

export const UnitCategory = model("base:unit_category", {
  label: "Unit category",
  help: "A kind of quantity, such as length or weight; quantities convert only between units of one category",
  display: "name",
  order: "name",

  fields: {
    name: f.string("Name").help("Name of the category, such as Length").pii(false).required().max(100),
  },

  checks: {
    name_unique: { unique: ["name"], message: "This category already exists" },
  },

  access: {
    can: { user: ["read"], admin: "all" },
  },
});
                                      

                                                     

// The principal: the framework reads sign-in, roles, companies and time zone from these fields
// (decisions 7.1). Only administrators write this model; what users change about themselves lives in
// base:user_preference. `company` and `tz` must stay here (the principal reads them), so a user cannot
// switch them alone yet: an open item in docs/status.md.
export const User = model("base:user", {
  label: "User",
  help: "A person who signs in",
  display: "name",
  order: "name",

  fields: {
    name: f.string("Name").help("Full name").pii().required().max(200),
    login: f.string("Login").help("Name or address the user signs in with").pii().required().max(254),
    active: f.bool("Active").help("Can sign in; inactive users keep their records and history").default(true),
    roles: f.refMany("base:role", "Roles").help("Roles that give the user rights"),
    company: f.ref("base:company", "Company").help("Company the user works in now; one of their companies"),
    companies: f.refMany("base:company", "Companies").help("Companies the user may work in and see records of"),
    tz: f.string("Time zone").help("IANA time zone dates and times are shown in, such as Europe/Brussels").pii(false).max(64).default("UTC"),
  },

  capabilities: { search: ["name", "login"] },

  checks: {
    login_unique: { unique: ["login"], message: "Another user already signs in with this login" },
    /**
     * The current company is one of the allowed companies. The framework never lets `company` widen what
     * `me.companies` grants (decisions 7.1); this keeps the stored value honest too.
     */
    company_allowed: {
      uses: (u) => [u.company, u.companies],
      test: (u) => u.company === null || u.companies.some((c) => c.id === u.company?.id) || "The user's company is not one of their companies",
      field: "company",
      message: "The user's company is one of their companies",
    },
    /**
     * The login is stored as sign-in looks it up (trimmed, lower case), so login_unique refuses a login
     * that differs from another only in case when it is written, not later when a password is set
     * (ZN-A517). Decisions 7.1 "Logins in the sign-in form".
     */
    login_sign_in_form: { uses: (u) => [u.login], test: (u) => loginInSignInForm(u.login), field: "login", message: "The login is lower case, without spaces at either end" },
  },

  principal: { login: "login", active: "active", roles: "roles.key", company: "company", companies: "companies", tz: "tz" },

  // Roles, companies and active, login fields grant access: only administrators write the principal
  // model and the models it points at for rights (decisions 7.1).
  access: {
    can: { user: ["read"], admin: "all" },
    rules: {
      /** Users read the users of the companies they are members of. */
      colleagues: { roles: ["user"], ops: ["read"], where: (u, me) => u.companies.in(me.companies) },
      /** Users read their own user record, also when they belong to no company yet. */
      themselves: { roles: ["user"], ops: ["read"], where: (u, me) => u.id.is(me.user) },
    },
  },
});
                                      

// What users change about themselves, kept apart from base:user: a self-service rule on the principal
// model would let a user give themselves roles (decisions 7.1).
export const UserPreference = model("base:user_preference", {
  label: "User preference",
  help: "How one user arranged their workspace",

  fields: {
    user: f.ref("base:user", "User").help("User the preferences belong to; the creating user when left empty").required().onDelete("cascade"),
    language: f.ref("base:language", "Language").help("Language the interface is shown in for this user; English when empty"),
    dock: f.json("Dock").help("Apps pinned to the dock, in order").pii(false),
    widgets: f.json("Widgets").help("Widgets on the home screen and where they sit").pii(false),
    windows: f.json("Windows").help("Open windows and tabs, with their size and position; tab titles may name records").pii(),
    panes: f.json("Panes").help("Docked pane layouts per view, which may name the records shown").pii(),
  },

  defaults: {
    /** New preferences belong to the user who creates them; a run as a role (a job) has no user to give. */
    user: {
      get(ctx) {
        if (ctx.user === null) throw new Error("preferences belong to a user: give user when a job creates them");
        return ctx.user;
      },
    },
  },

  checks: {
    user_unique: { unique: ["user"], message: "This user already has preferences" },
  },

  access: {
    can: { user: "all" },
    rules: {
      /** Users see and change only their own preferences. */
      own_preferences: { roles: ["user"], ops: "all", where: (p, me) => p.user.is(me.user) },
    },
  },
});
const __znS = __znRecords.frozenJson("[{\"code\":{\"k\":\"string\"}},[\"currency\",\"name\"],{\"code\":{\"k\":\"string\"}},[\"active\",\"decimals\",\"name\",\"symbol\"],{\"decimals\":{\"k\":\"int\"}},[\"active\",\"code\",\"name\",\"symbol\"],{\"code\":{\"k\":\"string\"}},[\"active\",\"direction\",\"name\"],{\"k\":\"ref\"},{\"base\":{\"k\":\"bool\"},\"category\":{\"k\":\"ref\",\"a\":[\"name\"]},\"factor\":{\"k\":\"decimal\"}},[\"active\",\"base_of\",\"decimals\",\"name\",\"symbol\"],{\"factor\":{\"k\":\"decimal\"}},[\"active\",\"base\",\"base_of\",\"category\",\"decimals\",\"name\",\"symbol\"],{\"decimals\":{\"k\":\"int\"}},[\"active\",\"base\",\"base_of\",\"category\",\"factor\",\"name\",\"symbol\"],{\"company\":{\"k\":\"ref\",\"a\":[\"country\",\"currency\",\"name\",\"parent\"]},\"companies\":{\"k\":\"ref_many\",\"a\":[\"country\",\"currency\",\"name\",\"parent\"]}},[\"active\",\"login\",\"name\",\"roles\",\"tz\"],{\"login\":{\"k\":\"string\"}},[\"active\",\"companies\",\"company\",\"name\",\"roles\",\"tz\"],{\"k\":\"ref\"}]");
export function base$country$check$code_format(batch, params) {
  const e = __znRuntime.definition("base:country")["checks"]["code_format"];
  return __znRecords.check((r, c) => e.test(r, c), "The ISO code is two capital letters", "code", __znS[0], batch, params, __znS[1]);
}
export function base$currency$check$code_format(batch, params) {
  const e = __znRuntime.definition("base:currency")["checks"]["code_format"];
  return __znRecords.check((r, c) => e.test(r, c), "The ISO code is three capital letters", "code", __znS[2], batch, params, __znS[3]);
}
export function base$currency$check$decimals_range(batch, params) {
  const e = __znRuntime.definition("base:currency")["checks"]["decimals_range"];
  return __znRecords.check((r, c) => e.test(r, c), "Decimals are from 0 to 6", "decimals", __znS[4], batch, params, __znS[5]);
}
export function base$language$check$code_format(batch, params) {
  const e = __znRuntime.definition("base:language")["checks"]["code_format"];
  return __znRecords.check((r, c) => e.test(r, c), "The code is a BCP 47 language tag", "code", __znS[6], batch, params, __znS[7]);
}
export function base$unit$compute$base_of(batch) {
  const e = __znRuntime.definition("base:unit")["computes"]["base_of"];
  return __znRecords.compute((r) => e.get(r), "base_of", __znS[8], __znS[9], batch, __znS[10]);
}
export function base$unit$check$factor_positive(batch, params) {
  const e = __znRuntime.definition("base:unit")["checks"]["factor_positive"];
  return __znRecords.check((r, c) => e.test(r, c), "The factor is above zero", "factor", __znS[11], batch, params, __znS[12]);
}
export function base$unit$check$decimals_range(batch, params) {
  const e = __znRuntime.definition("base:unit")["checks"]["decimals_range"];
  return __znRecords.check((r, c) => e.test(r, c), "Decimals are from 0 to 6", "decimals", __znS[13], batch, params, __znS[14]);
}
export function base$user$check$company_allowed(batch, params) {
  const e = __znRuntime.definition("base:user")["checks"]["company_allowed"];
  return __znRecords.check((r, c) => e.test(r, c), "The user's company is one of their companies", "company", __znS[15], batch, params, __znS[16]);
}
export function base$user$check$login_sign_in_form(batch, params) {
  const e = __znRuntime.definition("base:user")["checks"]["login_sign_in_form"];
  return __znRecords.check((r, c) => e.test(r, c), "The login is lower case, without spaces at either end", "login", __znS[17], batch, params, __znS[18]);
}
export function base$user_preference$default$user(batch, params) {
  const e = __znRuntime.definition("base:user_preference")["defaults"]["user"];
  return __znRecords.defaults((c) => e.get(c), "user", __znS[19], batch, params);
}
