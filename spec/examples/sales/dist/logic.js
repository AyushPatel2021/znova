/* Contains code from @znova/sdk, Apache-2.0, see NOTICE */ const __znHardener = (() => {

































       function hardener(every = false)         {

  const MUTABLE = ["Map", "Set", "WeakMap", "WeakSet", "WeakRef", "Date", "ArrayBuffer", "SharedArrayBuffer"];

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

    const stack           = [value];
    let top = 1;
    while (top > 0) {
      top -= 1;
      const at = stack[top];
      if (at === undefined || apply(weakHas, hardened, [at]) || apply(weakHas, builtins, [at])) continue;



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
const __znDecimal = (() => {
























const MODES                      = ["half_up", "half_even", "down", "up", "floor", "ceiling"];


const MAX_SCALE = 16383;








const BigIntOf = BigInt;
const RangeErrorOf = RangeError;
const StringOf = String;
const { isSafeInteger } = Number;
const { stringify } = JSON;
const callOf = Function.prototype.call;
const bindOf = Function.prototype.bind;

function uncurry                           (method                            )                             {
  return bindOf.call(callOf, method)                              ;
}
const slice = uncurry(String.prototype.slice)                                                         ;
const indexOf = uncurry(String.prototype.indexOf)                                            ;
const padStart = uncurry(String.prototype.padStart)                                                          ;
const push = uncurry(Array.prototype.push)                                     ;

const MODE_LIST = MODES.join(", ");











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


function checkCut(scale        , mode          )       {
  if (!isSafeInteger(scale) || scale < 0 || scale > MAX_SCALE) {
    throw new RangeErrorOf(`scale must be a whole number from 0 to ${MAX_SCALE}, got ${StringOf(scale)}`);
  }
  if (!isMode(mode)) throw new RangeErrorOf(`${stringify(mode)} is not a rounding mode: use ${MODE_LIST}`);
}


function format(units        , scale        )         {
  const negative = units < 0n;
  const digits = padStart(`${negative ? -units : units}`, scale + 1, "0");
  const whole = slice(digits, 0, digits.length - scale);
  const text = scale === 0 ? whole : `${whole}.${slice(digits, digits.length - scale)}`;
  return negative ? `-${text}` : text;
}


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


function rescale(units        , from        , to        , mode          )         {
  return to >= from ? units * 10n ** BigIntOf(to - from) : divide(units, 10n ** BigIntOf(from - to), mode);
}


       function isDecimal(text        )          {
  return typeof text === "string" && canonical(text);
}


       function add(a        , b        )         {
  return formatDecimal(addParsed(parse(a), parse(b)));
}


       function sub(a        , b        )         {
  return formatDecimal(subParsed(parse(a), parse(b)));
}


       function mul(a        , b        , scale        , mode           = "half_up")         {
  checkCut(scale, mode);
  const x = parse(a);
  return format(product(x, parse(b), scale, mode), scale);
}


       function div(a        , b        , scale        , mode           = "half_up")         {
  checkCut(scale, mode);
  const x = parse(a);
  return format(quotient(x, parse(b), scale, mode), scale);
}


       function round(a        , scale        , mode           = "half_up")         {
  checkCut(scale, mode);
  const x = parse(a);
  return format(rescale(x.units, x.scale, scale, mode), scale);
}


       function compare(a        , b        )             {
  const x = parse(a);
  const y = parse(b);
  const scale = x.scale > y.scale ? x.scale : y.scale;
  const l = rescale(x.units, x.scale, scale, "down");
  const r = rescale(y.units, y.scale, scale, "down");
  return l < r ? -1 : l > r ? 1 : 0;
}


       function sum(values                   )         {
  const parsed           = [];
  for (let i = 0; i < values.length; i += 1) push(parsed, parse(values[i] ?? ""));
  return formatDecimal(sumParsed(parsed));
}




       function parseDecimal(text        )         {
  return parse(text);
}






       function formatDecimal(value        )         {
  const { units, scale } = value;
  if (typeof units !== "bigint" || !isSafeInteger(scale) || scale < 0) {
    throw new RangeErrorOf(`not a Parsed decimal: units must be a BigInt and scale a whole number from 0 up, got ${typeof units} and ${StringOf(scale)}`);
  }
  return format(units, scale);
}


       function addParsed(x        , y        )         {
  const scale = x.scale > y.scale ? x.scale : y.scale;
  return { units: rescale(x.units, x.scale, scale, "down") + rescale(y.units, y.scale, scale, "down"), scale };
}


       function subParsed(x        , y        )         {
  const scale = x.scale > y.scale ? x.scale : y.scale;
  return { units: rescale(x.units, x.scale, scale, "down") - rescale(y.units, y.scale, scale, "down"), scale };
}


       function mulParsed(x        , y        , scale        , mode           = "half_up")         {
  checkCut(scale, mode);
  return { units: product(x, y, scale, mode), scale };
}


       function divParsed(x        , y        , scale        , mode           = "half_up")         {
  checkCut(scale, mode);
  return { units: quotient(x, y, scale, mode), scale };
}


       function roundParsed(x        , scale        , mode           = "half_up")         {
  checkCut(scale, mode);
  return { units: rescale(x.units, x.scale, scale, mode), scale };
}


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


function product(x        , y        , scale        , mode          )         {
  return rescale(x.units * y.units, x.scale + y.scale, scale, mode);
}


function quotient(x        , y        , scale        , mode          )         {
  const shift = scale - x.scale + y.scale;
  const n = shift >= 0 ? x.units * 10n ** BigIntOf(shift) : x.units;
  const d = shift >= 0 ? y.units : y.units * 10n ** BigIntOf(-shift);
  return divide(n, d, mode);
}


function isMode(mode         )                   {
  return mode === "half_up" || mode === "half_even" || mode === "down" || mode === "up" || mode === "floor" || mode === "ceiling";
}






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
return __znHardener()({ add, addParsed, compare, div, divParsed, formatDecimal, isDecimal, mul, mulParsed, parseDecimal, round, roundParsed, sub, subParsed, sum, sumParsed });
})();
const { compare } = __znDecimal;
const __znRuntime = (() => {







const hardener = __znHardener;


       const BUNDLED = ["always", "extend", "f", "me", "model", "never", "today"]         ;






const { freeze, getOwnPropertyDescriptors, getPrototypeOf, hasOwn, keys } = Object;
const isArray = Array.isArray;
const objectPrototype = Object.prototype;
const arrayPrototype = Array.prototype;
const functionPrototype = Function.prototype;
const ErrorOf = Error;
const callOf = Function.prototype.call;
const bindOf = Function.prototype.bind;

function uncurry                           (method                            )                             {
  return bindOf.call(callOf, method)                              ;
}
const mapGet = uncurry(Map.prototype.get)                                                   ;
const mapSet = uncurry(Map.prototype.set)                                                         ;
const mapHas = uncurry(Map.prototype.has)                                             ;




const harden = hardener(true);











const HOLDS_FUNCTION = freeze                                                                                                  ({ capabilities: true });

const sections = new Map                 ();

function keep(id        , def         )       {
  if (mapHas(sections, id)) throw new ErrorOf(`${id} is defined twice in the bundle`);
  freezeSections(def);
  mapSet(sections, id, def);
}












function freezeSections(def         )       {
  if (typeof def !== "object" || def === null || isArray(def)) throw new ErrorOf("a definition is not an object literal");
  for (const { name, value: section } of plainValues(def, "a definition")) {
    if (typeof section === "function") throw new ErrorOf("a section of a definition is a function, not plain data");
    if (typeof section !== "object" || section === null) continue;
    for (const { value: entry } of plainValues(section, "a section of a definition")) {
      if (typeof entry === "function") {
        if (!hasOwn(HOLDS_FUNCTION, name)) throw new ErrorOf("an entry of a section is a function, not plain data");
        plainValues(entry, "a function of a section");
        continue;
      }
      if (typeof entry !== "object" || entry === null) continue;
      plainValues(entry, "an entry of a section");
    }
  }
  harden(def);
}





function plainValues(value        , what        )                                                       {
  const prototype          = getPrototypeOf(value);
  if (typeof value === "function") {
    if (prototype !== functionPrototype) throw new ErrorOf(`${what} inherits from something other than a plain function`);
  } else if (prototype !== null && prototype !== objectPrototype && !(prototype === arrayPrototype && isArray(value))) {
    throw new ErrorOf(`${what} inherits from something other than a plain object`);
  }
  const out                                                       = [];
  const descriptors                                               = getOwnPropertyDescriptors(value);
  for (const name of keys(descriptors)) {
    const descriptor = descriptors[name];
    if (descriptor === undefined) continue;
    if (hasOwn(descriptor, "get") || hasOwn(descriptor, "set")) throw new ErrorOf(`${what} has a getter or a setter, not plain data`);
    out.push({ name, value: descriptor.value });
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


       function definition(id        )                                                                                        {
  const def = mapGet(sections, id);
  if (def === undefined) throw new ErrorOf(`the bundle has no model file for ${id}`);
  return def                                                                                         ;
}



const chain         = new Proxy(freeze({}), { __proto__: null, get: () => () => chain }                        );

       const f         = new Proxy(freeze({}), { __proto__: null, get: () => () => chain }                        );

       const me = harden({ user: { $ctx: "user" }, company: { $ctx: "company" }, companies: { $ctx: "companies" }, tenant: { $ctx: "tenant" } });



const day = harden({ $date: "today", plus: () => day, minus: () => day });

       function today()             {
  return day;
}


const ALWAYS = harden({ and: []            });
const NEVER = harden({ or: []            });

       function always()                                     {
  return ALWAYS;
}

       function never()                                    {
  return NEVER;
}









       function entry(id        , section        , name        , call        )                                    {
  const kept                                    = definition(id);
  const list = hasOwn(kept, section) ? kept[section] : undefined;
  const found = typeof list === "object" && list !== null && hasOwn(list, name) ? (list                                     )[name] : undefined;
  if (typeof found !== "object" || found === null || !hasOwn(found, call) || typeof (found                                     )[call] !== "function") {
    throw new ErrorOf(`the model file of ${id} keeps no ${section}.${name} with a function ${call}, though the build recorded one: a definition must come out the same each time its file runs`);
  }
  return found                                     ;
}
return __znHardener()({ BUNDLED, always, definition, entry, extend, f, me, model, never, today });
})();
const { extend, f, model } = __znRuntime;
const __znRecords = (() => {





















const hardener = __znHardener;



















































const CODE_WRITE = "ZN-M055";
const CODE_MAIL = "ZN-M108";
const CODE_READ = "ZN-M052";
const CODE_COMPANIES_PAGE = "ZN-L620";

const CODE_OPEN = "ZN-L633";

const CODE_NO_DECIMALS = "ZN-S360";

const CODE_DECIMALS = "ZN-S363";

const CODE_NO_CURRENCY = "ZN-H411";

const CODE_MIXED = "ZN-H871";

const MAX_CURRENCY_DECIMALS = 18;


const DIGITS = /^-?[0-9]+$/;

const ZERO = /^-?0(?:\.0*)?$/;












const { freeze, hasOwn, entries, keys, getPrototypeOf, setPrototypeOf, getOwnPropertyNames, getOwnPropertySymbols } = Object;
const objectPrototype = Object.prototype;
const arrayPrototype = Array.prototype;








const defineProperty = Object.defineProperty                                                           ;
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
const setDelete = uncurry(Set.prototype.delete)                                        ;
const charCodeAt = uncurry(String.prototype.charCodeAt)                                        ;
const ErrorOf = Error;
const TypeErrorOf = TypeError;
const StringOf = String;
const NumberOf = Number;
const ProxyOf = Proxy;

const harden = hardener();








function valid(bits                        , i        )          {
  return bits === undefined || (((bits[i >> 3] ?? 0) >> (i & 7)) & 1) === 1;
}

function fail(code        , message        )        {
  return new ErrorOf(`${code}: ${message}`);
}







let frameOf                                ;

let isRecord                                 ;
let rowOf                                 ;
let relationsOf                                                  ;
let recorderOf                                 ;
let writtenOf                                                ;

let handleId                                    ;


class RecordBase {
           #f       ;
           #i        ;

           #rel = { __proto__: null }                                      ;
  constructor(frame       , i        ) {
    this.#f = frame;
    this.#i = i;
  }
  static {
    frameOf = (record) => record.#f;
    rowOf = (record) => record.#i;
    relationsOf = (record) => record.#rel;
    isRecord = (v)                  => #f in v;
  }
}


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




const classes = new WeakMapOf                                             ();
const idOnly        = freeze({});
const NONE                    = freeze([]);




       const SYSTEM_VALUES                    = freeze(["version", "created_at", "updated_at", "created_by", "updated_by"]);
const SYSTEM_NAMES = setOf(SYSTEM_VALUES);


const formulas = new WeakMapOf                                         ();


function getter(name        , col     )                          {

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
        return function (          ) {
          const f = frameOf(this);
          const i = rowOf(this);
          const c = f.cols[name]                 ;
          return valid(f.valid[name], i) ? handle(c, c[i] ?? 0n) : null;
        };
      }
      return relation(name, sub, true, true, absent);
    case "ref_many":
    case "children":

      return relation(name, sub ?? idOnly, false, col.k === "ref_many", absent);
    default:
      return function (          ) {
        const v = (frameOf(this).cols[name]              )[rowOf(this)];
        return v ?? null;
      };
  }
}


const identities = new WeakMapOf                             ();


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


function handle(at        , id        )                          {
  return identity(at, id, () => new Handle(id));
}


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

    for (let j = from; j < to; j += 1) push(rows, ids === undefined ? new Row(nested, j) : identity(nested, ids[j] ?? 0n, () => new Row(nested, j)));
    const value = single ? (rows[0] ?? null) : freeze(rows);
    put(known, name, value);
    return value;
  };
}






       function rowClass(shape       , absent                    = NONE)           {
  let byAbsent = weakGet(classes, shape);
  if (byAbsent === undefined) {
    byAbsent = new WeakMapOf();
    weakSet(classes, shape, byAbsent);
  }
  const found = weakGet(byAbsent, absent);
  if (found !== undefined) return found;
  const Row           = class extends RecordBase {

    constructor(frame       , i        ) {
      super(frame, i);

      freeze(this);
    }
  };
  const proto = Row.prototype          ;
  defineProperty(proto, "id", { __proto__: null, get: idGetter });
  const fields = entries(shape);
  for (let i = 0; i < fields.length; i += 1) {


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
        throw fail(CODE_READ, undeclared(name));
      },
    });
  }
  refuseSystem(proto, shape);

  if (onlySystem(fields)) refuseAll(proto, fields.length === 0 ? onlyId : undeclared);
  harden(Row);
  weakSet(byAbsent, absent, Row);
  return Row;
}

function idGetter(          )         {
  return recordId(this);
}


function recordId(record      )         {
  const ids = frameOf(record).cols["id"]                             ;
  if (ids === undefined) throw fail(CODE_READ, "this record has no id yet (it is being created)");
  return ids[rowOf(record)] ?? 0n;
}







function callCtx(params        )                          {
  const given = (params                                                     ).companies;
  const companies = given === undefined ? NONE : given;
  const count = (params                                        ).companiesCount ?? (companies === null ? 0 : companies.length);
  const next = (params                                              ).companiesNext ?? null;
  return { now: params.now, today: params.today, tz: params.tz, user: params.user, company: params.company, companies, companiesCount: count, companiesNext: next };
}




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
        const whole = idOf(v, name);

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
      const out                    = new ArrayOf               (n);
      for (let i = 0; i < n; i += 1) {
        const v = values[i];

        out[i] = v === null || v === undefined ? null : stringify(plainJson(v, name, (why) => { throw new TypeErrorOf(why); }, new SetOf        (), 1, MAX_JSON_DEPTH));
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


function idOf(v         , name        )         {
  if (typeof v === "bigint") return v;
  if (typeof v === "number" && isSafeInteger(v)) return BigIntOf(v);
  if (typeof v === "string" && exec(DIGITS, v) !== null) return BigIntOf(v);
  if (typeof v === "object" && v !== null && "id" in v) return idOf((v                   ).id, name);
  throw new TypeErrorOf(`${name}: expected a record or an id, got ${typeof v}`);
}




       function compute(get                           , name        , out     , shape       , batch       , absent                    )                {
  const Row = rowClass(shape, absent);
  const values            = new ArrayOf         (batch.length);
  for (let i = 0; i < batch.length; i += 1) values[i] = get(new Row(batch, i));
  return columnOf(name, out, values);
}


       function defaults(get                           , name        , out     , batch       , params        )                {
  const ctx = freeze(callCtx(params));
  const values            = new ArrayOf         (batch.length);
  for (let i = 0; i < batch.length; i += 1) values[i] = get(ctx);
  return columnOf(name, out, values);
}





       function formula(ast             , name        , out     , shape       , batch       , dec         , money               )                {
  const values                    = new ArrayOf               (batch.length);
  if (batch.length > 0) {
    const Row = rowClass(shape);
    const run = compiled(ast, dec, money);
    for (let i = 0; i < batch.length; i += 1) values[i] = run(new Row(batch, i)                                      );
  }
  return columnOf(name, out, values);
}


       function evaluate(ast             , row                         , dec         , money               )                {
  return compileFormula(ast, dec, money)(row);
}

function decimalOf(v         )          {
  if (v === null || v === undefined) return null;
  if (typeof v === "string") return v;
  if (typeof v === "bigint") return { units: v, scale: 0 };
  throw new TypeErrorOf(`a formula operand is ${typeof v}, not a number`);
}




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

























const createdOf = new WeakMapOf                      ();


class Recorder {
           ops            = [];
           messages           = [];

  companiesNext                     = undefined;

           run         = freeze({ __proto__: null });
          labels = 0;

                   updates = new MapOf                ();

                   creates = new MapOf                ();

          lastWrite = -1;

          lastDelete = -1;

                   deleted = new MapOf              ();

                   unique                     ;

           model        ;

                   writes                                 ;

                   sends                                 ;

                   writesList                   ;
                   sendsList                   ;

                   targets                     ;
                   targetsList                   ;

          opened                       = undefined;

  constructor(model        , options                           ) {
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


  allow(name        )       {
    if (this.writes !== undefined && !setHas(this.writes, name)) {
      throw fail(CODE_WRITE, `${name} is changed but not declared in the action's writes (${listText(this.writesList)})`);
    }
  }


  update(id        , name        , value         , links         )       {
    this.allow(name);
    const key = StringOf(id);
    let at = mapGet(this.updates, key);
    if (at === undefined || !this.joins(at, name, value, links)) {
      at = this.write({ op: "update", model: this.model, id: key, values: {} });
      mapSet(this.updates, key, at);
    }
    put((this.ops[at]                                       ).values, name, value);
  }

  create(model        , values                         )                {
    this.labels += 1;
    const tmp = `new${StringOf(this.labels)}`;
    mapSet(this.creates, tmp, this.write({ op: "create", model, tmp, values }));
    const handle                = freeze({ model, tmp });
    weakSet(createdOf, handle, { run: this.run, handle });
    return handle;
  }


  remove(model        , id                                   )       {
    this.lastDelete = this.write({ op: "delete", model, id: typeof id === "bigint" ? StringOf(id) : id });
    let gone = mapGet(this.deleted, model);
    if (gone === undefined) {
      gone = { ids: new SetOf        (), labels: new SetOf        (), count: 0 };
      mapSet(this.deleted, model, gone);
    }
    if (typeof id === "bigint") setAdd(gone.ids, id);
    else setAdd(gone.labels, id.tmp);
    gone.count += 1;
  }


  sendMail(id         , record         , options         )       {
    const bad = (why        )        => {
      throw fail(CODE_MAIL, `ctx.after.mail: ${why}`);
    };
    if (typeof id !== "string") return bad("give the mail id as a string, e.g. \"sales:quote_sent\"");
    if (this.sends === undefined || !setHas(this.sends, id)) return bad(`${id} is not in the action's sends (${listText(this.sendsList)})`);
    const target = this.recordRef(record, bad);

    this.recordModel(record, undefined, "give its id if the mail is about it: ctx.after.mail(id, record.id)", bad);
    const op                                                                                                                              = { op: "send_mail", mail: id, record: target };
    if (options !== undefined) {
      if (typeof options !== "object" || options === null || isArray(options)) return bad("options is an object: { to?, cc?, bcc?, key?, at? }");
      let extra = 0;
      const given = entries(options);
      for (let i = 0; i < given.length; i += 1) {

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
    const set           = this.messages.length === 0 ? { ops: this.ops } : { ops: this.ops, messages: this.messages };
    const paged = this.companiesNext === undefined ? set : { ...set, companiesNext: this.companiesNext };
    return this.opened === undefined ? paged : { ...paged, open: this.opened };
  }







          recordRef(record         , bad                        )          {
    let target         ;
    if (typeof record === "bigint") target = encode(record, undefined, "record", this);
    else if (typeof record === "object" && record !== null) {
      const entry = createdEntry(record);
      if (entry !== undefined) {
        if (entry.run !== this.run) return bad(`the created record ${entry.handle.tmp} is not part of this run`);
        target = { tmp: entry.handle.tmp };
      } else if ("id" in record) {

        const recordId          = (record                   ).id;
        if (typeof recordId === "bigint") target = encode(recordId, undefined, "record", this);
      }
    }
    return target === undefined ? bad("the record is a record of the batch, one this run created, or an id (bigint)") : target;
  }






  open(where         )       {
    const bad = (why        )        => {
      throw fail(CODE_OPEN, `ctx.open: ${why}`);
    };
    if (this.opened !== undefined) return bad("a run opens one screen, and this one already did (a run over several records opens one: open it from batch)");
    if (typeof where !== "object" || where === null || isArray(where)) return bad("give an object: { model?, record? or filter?, view?, target? }");
    let model                    ;
    let view                    ;
    let target                    ;
    let record         ;
    let filter         ;
    const given = entries(where);
    for (let i = 0; i < given.length; i += 1) {

      const pair = given[i];
      const key = pair?.[0] ?? "";
      const value          = pair?.[1];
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
    const out                          = {};
    if (record !== undefined) {
      const id = this.recordRef(record, bad);
      put(out, "model", this.recordModel(record, model, "name its model: { model, record } (a related record or a child row opens under its own model, never the action's)", bad));
      put(out, "id", id);
    } else {
      put(out, "model", model ?? this.model);
    }
    if (filter !== undefined) {
      if (typeof filter !== "object" || filter === null) return bad("filter is the filter JSON: an object, or a [path, op, value] list");
      put(out, "filter", plainJson(filter, "filter", bad, new SetOf        (), 1, MAX_OPEN_FILTER_DEPTH));
    }
    if (view !== undefined) put(out, "view", view);
    if (target !== undefined) put(out, "target", target);
    this.opened = out            ;
  }







          recordModel(record         , model                    , fix        , bad                        )         {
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







  delete(first         , second         )       {
    const bad = (why        )        => {
      throw fail(CODE_WRITE, `ctx.delete: ${why}`);
    };
    const named = typeof first === "string" ? first : undefined;
    if (named === undefined && second !== undefined) return bad("give a record, or a model id and a record");
    const record = named === undefined ? first : second;
    const id = this.recordRef(record, bad);
    const fix = "name its model: ctx.delete(model, record)";

    if (named === undefined && typeof record === "bigint") return bad(`the record is not one of the batch or one this run created, so ${fix}`);
    this.remove(this.recordModel(record, named, fix, bad), typeof id === "object" ? (id                            ) : BigIntOf(id                   ));
  }


          write(op         )         {
    const at = this.ops.length;
    push(this.ops, op);
    this.lastWrite = at;
    return at;
  }










          joins(at        , name        , value         , links         )          {
    if (this.lastWrite <= at) return true;
    const held = (this.ops[at]                                       ).values;
    const holds = hasOwn(held, name);
    if (holds && (typeof value !== "object" || value === null) && held[name] === value) return true;
    if (this.lastDelete > at || setHas(this.unique, name) || (links && this.lastLabel(value) > at)) return false;
    return !holds || (links && isArray(value));
  }


  goneOf(model        )                   {
    return mapGet(this.deleted, model);
  }


          lastLabel(value         )         {
    if (typeof value !== "object" || value === null) return -1;
    if (!isArray(value)) return mapGet(this.creates, (value                            ).tmp) ?? -1;
    let last = -1;
    for (let i = 0; i < value.length; i += 1) {
      const at = this.lastLabel(value[i]);
      if (at > last) last = at;
    }
    return last;
  }
}


       const MAX_MAIL_EXTRA = 50;

       const MAX_MAIL_KEY = 200;

       const MAX_ADDRESS = 254;


       function isMailKey(s        )          {
  return s !== "" && codePoints(s) <= MAX_MAIL_KEY && exec(NOT_IN_KEY, s) === null;
}


       function isAddress(s        )          {
  const at = indexOf(s, "@");
  if (at < 0) return false;
  const local = slice(s, 0, at);
  const domain = slice(s, at + 1);
  const plain = (part        )          => part !== "" && exec(NOT_IN_ADDRESS, part) === null;
  return utf8Length(s) <= MAX_ADDRESS && plain(local) && plain(domain) && indexOf(domain, ".") >= 0 && domain[0] !== "." && domain[domain.length - 1] !== "." && indexOf(domain, "..") < 0;
}


const NOT_IN_KEY = /[\p{Cc}\p{Cf}\s]/u;

const NOT_IN_ADDRESS = /[\p{Cc}\p{Cf}\p{Cs}\s<>"@,;:()[\]\\]/u;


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








function encode(v         , col                 , name        , rec          )          {
  if (v === undefined) throw fail(CODE_WRITE, `${name} was given undefined; write null to clear it`);
  if (v === null) return null;
  if (col?.k === "json") return jsonValue(v, name, new SetOf        (), 1);
  if (col?.k === "ref_many") {
    if (!isArray(v)) throw fail(CODE_WRITE, `${name} is a list of records`);
    const list = v             ;
    const out            = [];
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
    const onPath = new SetOf        ();
    if (!isArray(v)) return jsonValue(v, name, onPath, 1);
    const list                     = v;
    const out            = [];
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





function values(input         , kinds                   , what        , rec          , raw                          )                          {
  if (typeof input !== "object" || input === null) throw fail(CODE_WRITE, `${what} takes an object of field values`);
  noRecord(input, what);
  const out                          = {};
  const given = entries(input);
  for (let i = 0; i < given.length; i += 1) {
    const pair = given[i];
    const name = pair?.[0] ?? "";
    const col = kinds !== undefined && hasOwn(kinds, name) ? kinds[name] : undefined;

    put(out, name, encode(pair?.[1], col, name, rec));
    if (raw !== undefined) put(raw, name, pair?.[1]);
  }
  return out;
}


const drafts = new WeakMapOf                                   ();





function draftClass(reads       , fields       )             {
  let byFields = weakGet(drafts, reads);
  if (byFields === undefined) {
    byFields = new WeakMapOf();
    weakSet(drafts, reads, byFields);
  }
  const found = weakGet(byFields, fields);
  if (found !== undefined) return found;
  const Draft             = class extends DraftBase {

    constructor(frame       , i        , rec          ) {
      super(frame, i, rec);
      freeze(this);
    }
  };
  const proto = Draft.prototype          ;
  defineProperty(proto, "id", { __proto__: null, get: idGetter });

  const own = entries(fields);
  for (let at = 0; at < own.length; at += 1) {
    const field = own[at];
    const name = field?.[0] ?? "";
    const col      = field?.[1] ?? { k: "string" };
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
        get(               ) {
          const rows = base === undefined ? [] : (reflectApply(base, this, [])                      );
          const list = many ? refList(this, name, col, rows, loaded) : childList(this, name, col, rows, loaded);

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
      get(               ) {
        const own = writtenOf(this);

        if (hasOwn(own, name)) {
          if (col.k === "json") return jsonValue(own[name], name, new SetOf        (), 1);
          if (col.k !== "ref") return own[name];

          const record = readRef(own[name], base === undefined ? null : reflectApply(base, this, []));
          put(own, name, record);
          return record;
        }
        if (base === undefined) throw fail(CODE_READ, `${name} is read but not declared in uses`);
        return reflectApply(base, this, []);
      },
      set(                 value         ) {
        if (!writable(col)) throw fail(CODE_WRITE, `${name} is computed`);
        const rec = recorderOf(this);
        const json = encode(value, col, name, rec);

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
    value(                               input         ) {
      if (typeof input !== "object" || input === null) throw fail(CODE_WRITE, "set() takes an object of field values");
      noRecord(input, "set()");
      const given = entries(input);
      for (let i = 0; i < given.length; i += 1) {
        const pair = given[i];
        const name = pair?.[0] ?? "";
        if (!hasOwn(fields, name)) throw fail(CODE_WRITE, `set(): ${name} is not a field of the model`);
        if (fields[name]?.k === "ref_many") (this[name]                                ).set(pair?.[1]);
        else this[name] = pair?.[1];
      }
    },
  });
  refuseSystem(proto, reads);
  harden(Draft);
  weakSet(byFields, fields, Draft);
  return Draft;
}






function childList(parent           , name        , col     , rows                    , loaded                 )                     {
  const key = `\u0000${name}`;
  const own = writtenOf(parent);
  const rec = recorderOf(parent);
  const state = hasOwn(own, key) ? (own[key]              ) : { added: [], left: rows, seen: 0 };
  put(own, key, state);
  const added = state.added;
  const target = hasOwn(col, "t") ? (col.t ?? "") : "";
  const gone = rec.goneOf(target);

  if (gone !== undefined && gone.count !== state.seen) {
    state.left = without(state.left, gone);
    state.seen = gone.count;
  }
  const list = copyOf(state.left);
  for (let i = 0; i < added.length; i += 1) if (!isGone(gone, added[i])) push(list, added[i]);
  const inverse = hasOwn(col, "inv") ? (col.inv ?? "") : "";
  defineProperty(list, "add", {
    __proto__: null,
    value(input         ) {
      const raw                          = {};
      const kinds = loaded !== undefined && hasOwn(loaded, "s") ? loaded.s : undefined;
      const given = values(input, kinds, `${name}.add()`, rec, raw);
      if (hasOwn(given, inverse)) throw fail(CODE_WRITE, `${name}.add(): ${inverse} is set by the parent`);
      rec.allow(name);
      put(given, inverse, encode(recordId(parent), undefined, inverse, rec));

      const own                          = {};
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
    value(row         ) {
      rec.allow(name);
      const notMine = ()        => fail(CODE_WRITE, `${name}.remove(): the record is not one of this list; delete another record with ctx.delete(model, record)`);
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





function refList(parent           , name        , col     , rows                    , loaded                 )                     {
  const own = writtenOf(parent);
  const rec = recorderOf(parent);
  const target = hasOwn(col, "t") ? (col.t ?? "") : "";
  const now = ()            => {
    const from = hasOwn(own, name) ? (own[name]                      ) : rows;
    const gone = rec.goneOf(target);
    return gone === undefined ? copyOf(from) : without(from, gone);
  };
  const list = now();
  const current = ()            => {
    if (loaded === undefined && !hasOwn(own, name)) throw fail(CODE_READ, `${name} is changed by add/remove but not declared in uses`);
    return now();
  };
  const write = (next           )       => {

    rec.update(recordId(parent), name, encode(next, col, name, rec), true);
    put(own, name, linkedRows(next, rows));
  };

  const key = (v         )         => {
    const handle = createdHandle(v, rec);
    if (handle !== undefined) return handle.tmp;
    if (typeof v !== "object" || v === null) return StringOf(idScalar(v, name));
    const id = storedId(v);
    if (id === undefined) throw fail(CODE_WRITE, `${name} was given an object; give a value, a record or an id`);
    return StringOf(id);
  };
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
  const call = callCtx(params);
  return freeze({
    ...call,
    args: params.args ?? {},
    create(model         , input         ) {
      if (typeof model !== "string") throw fail(CODE_WRITE, "ctx.create(model, values) takes a model id");
      return rec.create(model, values(input, undefined, `ctx.create(${model})`, rec));
    },
    delete(first         , second         ) {
      rec.delete(first, second);
    },
    message(text         ) {
      if (typeof text !== "string") throw fail(CODE_WRITE, "ctx.message takes text");
      push(rec.messages, text);
    },
    moreCompanies() {
      const next = call["companiesNext"];
      if (typeof next !== "string") throw fail(CODE_COMPANIES_PAGE, "ctx.moreCompanies() asks for a next page of companies, and none follows (ctx.companiesNext is null)");
      rec.companiesNext = next;
    },
    after: freeze({
      mail(id         , record         , options          ) {
        rec.sendMail(id, record, options);
      },
      job() {
        throw fail("ZN-M053", "ctx.after.job effects are declared but not run yet: they need the jobs outbox");
      },
    }),
    open(where         ) {
      rec.open(where);
    },
  });
}





       function action(
  run                                          ,
  batchForm         ,
  model        ,
  reads       ,
  fields       ,
  batch       ,
  params        ,
  options                ,
)           {
  const rec = new Recorder(model, options);
  const Draft = draftClass(reads, fields);
  const ctx = actionCtx(params, rec);
  if (batchForm) {
    const rows         = [];
    for (let i = 0; i < batch.length; i += 1) push(rows, new Draft(batch, i, rec));
    nothing(run(freeze(rows), ctx), "batch");
  } else {
    for (let i = 0; i < batch.length; i += 1) nothing(run(new Draft(batch, i, rec), ctx), "run");
  }
  return rec.result();
}


       function suggest(get                           , shape       , batch       , absent                    )            {
  const Row = rowClass(shape, absent);
  const out            = [];
  for (let i = 0; i < batch.length; i += 1) push(out, get(new Row(batch, i)));
  return out;
}




class HandleBase {

           #id        ;
  constructor(id        ) {
    this.#id = id;

    defineProperty(this, "id", { __proto__: null, value: id, enumerable: true });
    freeze(this);
  }
  static {
    handleId = (v) => (#id in v ? v.#id : undefined);
  }
}
harden(HandleBase);





class Handle extends HandleBase {

  constructor(id        ) {
    super(id);
  }
}
refuseAll(Handle.prototype, onlyId);
harden(Handle);







function unloaded(list                    , name        )                     {

  const handler = {
    __proto__: null,
    get(target                    , key             )          {
      if (key === "add" || key === "remove" || key === "set") return reflectGet(target, key)           ;
      throw fail(CODE_READ, `${name} is read but not declared in uses`);
    },
  }                                    ;
  return new ProxyOf(list, handler);
}


function createdEntry(v         )                           {
  return typeof v === "object" && v !== null ? weakGet(createdOf, v) : undefined;
}





function createdHandle(v         , rec          )                            {
  const entry = createdEntry(v);
  if (entry === undefined) return undefined;
  if (entry.run !== rec.run) throw fail(CODE_WRITE, `the created record ${entry.handle.tmp} is not part of this run`);
  return entry.handle;
}



function compiled(ast             , dec         , money                          )      {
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






       function compileFormula(ast             , dec         , money               )      {
  if (holds(ast, "value")) {
    const text = ast.value;
    return () => text;
  }
  const cuts = cutsToCurrency(ast);
  if (cuts && money === undefined) throw fail(CODE_NO_DECIMALS, NO_DECIMALS);
  const ctx                       = money === undefined ? undefined : { d: 0, money };
  const run = compileNode(ast, dec, ctx);
  if (!cuts || ctx === undefined) {
    return (row) => {
      const v = run(row);
      return v === null || typeof v === "string" ? v : dec.formatDecimal(v);
    };
  }


  const at = hasOwn(ctx.money, "decimals") ? ctx.money.decimals : undefined;
  if (at === undefined) throw fail(CODE_NO_DECIMALS, NO_DECIMALS);
  const steps = pathSteps(at);
  return (row) => {
    ctx.d = decimalsOf(walk(row, steps));
    const v = run(row);
    return v === null || typeof v === "string" ? v : dec.formatDecimal(v);
  };
}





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

function compileNode(ast             , dec         , ctx                      )       {
  if (holds(ast, "field")) {
    const steps = pathSteps(ast.field);
    return (row) => decimalOf(walk(row, steps));
  }
  if (holds(ast, "value")) {

    const value          = dec.isDecimal(ast.value) ? parsed(ast.value, dec) : ast.value;
    return () => value;
  }
  if (ast.op === "sum") {
    const steps = pathSteps(ast.path);
    const path = ast.path;
    const term = compileNode(ast.of, dec, ctx);
    const mixed = mixCheck(ast, ctx);
    return (row) => {
      const items = walk(row, steps);
      if (mixed !== undefined && isArray(items)) mixed(row, items                             );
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

        if (typeof b === "object" ? b.units === 0n : exec(ZERO, b) !== null) return null;
        return dec.divParsed(parsed(a, dec), parsed(b, dec), scale, mode);
      };
    }
  }
}








       function frozen   (data   )    {
  if (typeof data === "object" && data !== null) {
    const names = keys(data);
    for (let i = 0; i < names.length; i += 1) frozen((data                           )[names[i] ?? ""]);
    freeze(data);
  }
  return data;
}






       function frozenJson(text        )          {
  return frozen(parseJson(text)           );
}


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


function modeOf(ast             )           {
  return hasOwn(ast, "mode") && "mode" in ast ? (ast.mode ?? "half_up") : "half_up";
}


function holds                                       (ast             , key   )                                                              {
  return hasOwn(ast, key);
}


function setOf(list                   )              {
  const set = new SetOf        ();
  for (let i = 0; i < list.length; i += 1) setAdd(set, list[i] ?? "");
  return set;
}




const REF      = freeze({ k: "ref" });


function copyOf   (list              )      {
  const out      = [];
  for (let i = 0; i < list.length; i += 1) push(out, list[i]     );
  return out;
}


function positionOf(list                    , item         )         {
  for (let i = 0; i < list.length; i += 1) if (list[i] === item) return i;
  return -1;
}


function listText(list                   )         {
  let text = "";
  for (let i = 0; i < list.length; i += 1) text = i === 0 ? (list[i] ?? "") : `${text}, ${list[i] ?? ""}`;
  return text === "" ? "none" : text;
}


function put(target                         , key        , value         )       {
  defineProperty(target, key, { __proto__: null, value, writable: true, enumerable: true, configurable: true });
}


function codePoints(s        )         {
  let n = 0;
  for (let i = 0; i < s.length; i += 1) {
    const c = charCodeAt(s, i);
    if (c >= 0xd800 && c <= 0xdbff && i + 1 < s.length && charCodeAt(s, i + 1) >= 0xdc00 && charCodeAt(s, i + 1) <= 0xdfff) i += 1;
    n += 1;
  }
  return n;
}


function writable(col     )          {
  return hasOwn(col, "w") && col.w === true;
}


function refuseSystem(proto        , loaded       )       {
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




const CURRENCY_SCALE = "currency";
const NO_DECIMALS = "a formula cuts to the currency's decimals, but its evaluator was given none (internal)";

































function currencyCtx(ctx                      )           {
  if (ctx === undefined) throw fail(CODE_NO_DECIMALS, NO_DECIMALS);
  return ctx;
}


function cutsToCurrency(ast             )          {
  if (holds(ast, "field") || holds(ast, "value")) return false;
  if (ast.op === "sum") return cutsToCurrency(ast.of);
  if (holds(ast, "scale") && ast.scale === CURRENCY_SCALE) return true;
  for (let i = 0; i < ast.args.length; i += 1) {
    const arg = ast.args[i];
    if (arg !== undefined && cutsToCurrency(arg)) return true;
  }
  return false;
}


function fieldsOf(ast             , prefix        , out          )       {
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


function currencyKey(v         )                {
  if (v === null || v === undefined) return null;
  if (typeof v === "string") return v;
  if (typeof v === "bigint" || typeof v === "number") return StringOf(v);
  if (typeof v === "object") return currencyKey((v                           )["id"]);
  throw new TypeErrorOf(`a currency reference is ${typeof v}`);
}






function mixCheck(sum                                              , ctx                      )                                                                                                  {
  if (ctx === undefined) return undefined;
  const { money } = ctx;
  const terms = hasOwn(money, "terms") ? money.terms : undefined;
  const owner = hasOwn(money, "currency") ? money.currency : undefined;
  const fields = hasOwn(money, "money") ? money.money : undefined;
  const into = hasOwn(money, "into") ? money.into : "money";
  if (terms === undefined || fields === undefined || !hasOwn(terms, sum.path)) return undefined;
  const step = terms[sum.path] ?? "";
  const moneyFields = setOf(fields);
  const read           = [];
  fieldsOf(sum.of, `${sum.path}.`, read);
  let reads = false;
  for (let i = 0; i < read.length; i += 1) if (setHas(moneyFields, read[i] ?? "")) reads = true;
  if (!reads) return undefined;
  const path = sum.path;
  if (into === "decimal") {
    return (_row, items) => {
      let first                = null;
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


function decimalsOf(v         )         {
  if (v === null || v === undefined) throw fail(CODE_NO_CURRENCY, "this record's currency has no decimals (no currency, or one the caller cannot read)");
  const n = typeof v === "bigint" || typeof v === "number" ? NumberOf(v) : typeof v === "string" && exec(DIGITS, v) !== null ? NumberOf(v) : -1;
  if (!isInteger(n) || n < 0 || n > MAX_CURRENCY_DECIMALS) {
    const shown = typeof v === "string" || typeof v === "number" || typeof v === "bigint" ? StringOf(v) : typeof v;
    throw fail(CODE_DECIMALS, `a currency's decimals are ${shown}, not a whole number from 0 to ${StringOf(MAX_CURRENCY_DECIMALS)}`);
  }
  return n;
}




const DEFAULT_TARGETS                    = freeze(["current"]);


const BLANK = /^\p{White_Space}*$/u;






       const MAX_OPEN_FILTER_DEPTH = 125;





       const MAX_JSON_DEPTH = 123;


function draftRecorder(record         )                       {
  if (typeof record !== "object" || record === null) return undefined;
  try {
    return recorderOf(record             );
  } catch {

    return undefined;
  }
}

















function optionList(options                           , key                     )                                {
  return options !== undefined && hasOwn(options, key) ? options[key] : undefined;
}








function plainJson(value         , at        , bad                        , onPath             , depth        , most        )          {
  if (value === null || typeof value === "string" || typeof value === "boolean") return value;
  if (typeof value === "number") return isFinite(value) ? value : bad(`${at} is ${StringOf(value)}, which JSON cannot hold`);
  if (typeof value === "bigint") return bad(`${at} is a bigint, which JSON cannot hold: write an id as a number or as its decimal text`);
  if (typeof value !== "object") return bad(`${at} is ${typeof value === "undefined" ? "undefined" : `a ${typeof value}`}, not JSON data`);
  if (setHas(onPath, value)) return bad(`${at} holds itself`);
  if (depth > most) return bad(`${at} nests a list or an object deeper than ${StringOf(most)} levels, past what the host reads`);
  if (createdEntry(value) !== undefined || storedId(value) !== undefined) return bad(`${at} is a record, not JSON data: write its id as a number or as its decimal text`);
  if (getOwnPropertySymbols(value).length > 0) return bad(`${at} has a symbol key, not JSON data`);
  const prototype          = getPrototypeOf(value);
  setAdd(onPath, value);
  let out                                     ;
  if (isArray(value)) {
    if (prototype !== arrayPrototype) return bad(`${at} is not a plain array`);
    const list                     = value;
    const copy            = [];
    for (let i = 0; i < list.length; i += 1) push(copy, plainJson(list[i], `${at}/${StringOf(i)}`, bad, onPath, depth + 1, most));
    out = copy;
  } else {
    if (prototype !== objectPrototype && prototype !== null) return bad(`${at} is not a plain object`);
    const copy                          = {};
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




function storedId(v        )                     {
  return isRecord(v) ? recordId(v) : handleId(v);
}


function isRowOf(row         , rows                    )                    {
  if (rows.length === 0 || typeof row !== "object" || row === null || !isRecord(row)) return false;
  const first = rows[0]              ;
  const at = rowOf(row) - rowOf(first);
  return frameOf(row) === frameOf(first) && at >= 0 && at < rows.length;
}


function linkedRows(list                    , rows                    )                     {
  let byId                                  ;
  const out            = [];
  for (let i = 0; i < list.length; i += 1) {
    const v = list[i];
    let row          = null;
    if (typeof v !== "object") {
      if (byId === undefined) {
        byId = new MapOf                 ();
        for (let j = 0; j < rows.length; j += 1) mapSet(byId, storedId(rows[j]          ) ?? 0n, rows[j]);
      }
      row = mapGet(byId, BigIntOf(v                            )) ?? null;
    }
    push(out, readRef(v, row));
  }
  return out;
}


function nothing(result         , form                 )       {
  if (result !== undefined) throw fail(CODE_WRITE, `${form} returned a value: an action returns nothing, it writes through its records and ctx`);
}


function jsonValue(v         , at        , onPath             , depth        )          {
  return plainJson(v, at, (why) => { throw fail(CODE_WRITE, why); }, onPath, depth, MAX_JSON_DEPTH);
}


const MODEL_ID = /^[a-z][a-z0-9]*(?:_[a-z0-9]+)*:[a-z][a-z0-9]*(?:_[a-z0-9]+)*$/;


function modelText(model        )         {
  return exec(MODEL_ID, model) !== null ? `a ${model}` : "of the model named";
}


const PLAIN_KEY = /^[A-Za-z0-9_]{1,63}$/;


function keyText(key        )         {
  return exec(PLAIN_KEY, key) !== null ? key : "*";
}




const MAX_INT = 9223372036854775807n;
const MIN_INT = -9223372036854775808n;
const MAX_DAY = 2147483647;
const MIN_DAY = -2147483648;


function noRecord(input        , what        )       {
  if (createdEntry(input) === undefined && storedId(input) === undefined) return;
  throw fail(CODE_WRITE, `${what} was given a record, not field values: name each field to copy ({ product: line.product }), since a record spreads to nothing`);
}


function idScalar(v         , name        )         {
  if (typeof v === "bigint" || (typeof v === "number" && isSafeInteger(v)) || (typeof v === "string" && exec(DIGITS, v) !== null)) return BigIntOf(v);
  throw fail(CODE_WRITE, `${name} was given a ${typeof v === "string" ? "text" : typeof v} that is not an id: give a record or an id (a shipped key is no id)`);
}


function readBack(v         , json         , loaded                 )          {
  if (loaded?.k === "json") return json;
  if (loaded?.k === "ref") return readRef(v, null);
  if (loaded?.k === "ref_many" && isArray(v)) return freeze(linkedRows(v, NONE));
  return v;
}





function readRef(v         , before         )          {
  if (v === null || v === undefined) return null;
  if (typeof v === "object") {
    const entry = createdEntry(v);
    return entry === undefined || isCreatedRow(v) ? v : createdRow(entry, new Pending({}));
  }
  const id = BigIntOf(v                            );
  if (typeof before === "object" && before !== null && storedId(before) === id) return before;
  return new Linked(id);
}


function createdRow(entry              , row             )         {
  weakSet(createdOf, row, entry);
  return row;
}

let givenOf                                                          ;

let isCreatedRow                         ;


class CreatedBase {
           #given                                   ;
  constructor(given                                   ) {
    this.#given = given;
    freeze(this);
  }
  static {
    givenOf = (row) => row.#given;
    isCreatedRow = (v) => #given in v;
  }
}
harden(CreatedBase);


const createdClasses = new WeakMapOf                   ();

const notKnown = (name        )         => `${name} of a record this run creates is not known before it is saved: read only what the action gave it`;


class Pending extends CreatedBase {

  constructor(given                                   ) {
    super(given);
  }
}
refuseAll(Pending.prototype, (name) => `${name} of a record this run creates is not read through a reference: use the value the action gave it, and what the save decides in a later run`);
harden(Pending);


class Linked extends HandleBase {

  constructor(id        ) {
    super(id);
  }
}
refuseAll(Linked.prototype, (name) => `${name} is read of a record this run linked by its id: only its id is known, since the run loads records before the action starts`);
harden(Linked);





function createdClass(loaded                 )               {

  if (loaded === undefined) return Pending;
  const found = weakGet(createdClasses, loaded);
  if (found !== undefined) return found;
  const Row               = class extends CreatedBase {

    constructor(given                                   ) {
      super(given);
    }
  };
  const proto = Row.prototype          ;
  const absent = hasOwn(loaded, "a") ? (loaded.a ?? NONE) : NONE;
  for (let i = 0; i < absent.length; i += 1) refuse(proto, absent[i] ?? "", (name) => `${name} is read but not declared in uses`);

  for (let i = 0; i < SYSTEM_VALUES.length; i += 1) refuse(proto, SYSTEM_VALUES[i] ?? "", notKnown);
  const shape = hasOwn(loaded, "s") && loaded.s !== undefined ? entries(loaded.s) : [];
  for (let i = 0; i < shape.length; i += 1) {
    const name = shape[i]?.[0] ?? "";
    const json = shape[i]?.[1].k === "json";
    if (hasOwn(proto, name)) continue;
    defineProperty(proto, name, {
      __proto__: null,
      get(                 ) {
        const given = givenOf(this);
        if (!hasOwn(given, name)) throw fail(CODE_READ, notKnown(name));
        return json ? jsonValue(given[name], name, new SetOf        (), 1) : given[name];
      },
    });
  }
  refuseAll(proto, notKnown);
  harden(Row);
  weakSet(createdClasses, loaded, Row);
  return Row;
}


const OBJECT_MEMBERS                      = setOf(getOwnPropertyNames(objectPrototype));


function refuse(proto        , name        , why                          )       {
  if (hasOwn(proto, name)) return;
  defineProperty(proto, name, {
    __proto__: null,
    get() {
      throw fail(CODE_READ, why(name));
    },
  });
}







function refuseAll(proto        , why                          )       {
  const handler = {
    __proto__: null,
    get(target        , key             )          {
      if (typeof key !== "string" || key === "toJSON" || setHas(OBJECT_MEMBERS, key)) return reflectGet(target, key)           ;
      throw fail(CODE_READ, why(key));
    },
  }                        ;
  setPrototypeOf(proto, harden(new ProxyOf(getPrototypeOf(proto)          , handler)));
}


function onlyId(name        )         {
  return `${name} is read but not declared in uses (only the id of this record is)`;
}


function undeclared(name        )         {
  return `${name} is read but not declared in uses`;
}


function onlySystem(fields                                     )          {
  for (let i = 0; i < fields.length; i += 1) {
    if (!setHas(SYSTEM_NAMES, fields[i]?.[0] ?? "")) return false;
  }
  return true;
}
















function isGone(gone                  , record         )          {
  if (gone === undefined || typeof record !== "object" || record === null) return false;

  if (isRecord(record)) return setHas(gone.ids, recordId(record));
  const label = createdEntry(record)?.handle.tmp;
  if (label !== undefined) return setHas(gone.labels, label);
  const id = handleId(record);
  return id !== undefined && setHas(gone.ids, id);
}


function without(list                    , gone      )            {
  const out            = [];
  for (let i = 0; i < list.length; i += 1) if (!isGone(gone, list[i])) push(out, list[i]);
  return out;
}
return __znHardener()({ MAX_ADDRESS, MAX_JSON_DEPTH, MAX_MAIL_EXTRA, MAX_MAIL_KEY, MAX_OPEN_FILTER_DEPTH, SYSTEM_VALUES, action, check, checkBatch, compileFormula, compute, defaults, evaluate, formula, frozen, frozenJson, isAddress, isMailKey, rowClass, suggest });
})();
                                       

export const ContactSales = extend("contacts:contact", {
  fields: {
    credit_limit: f.decimal("Credit limit", 16, 2).help("Most the customer may owe before orders are held"),
    orders: f.children("sales:order", "Sales orders").help("Orders placed by this contact").inverse("customer"),
  },

  access: {
    rules: {
      /** Salespeople read contacts whose company has a name. */
      customers_of_company: { roles: ["sales:user"], ops: ["read"], where: (c) => c.company.name.isSet() },
    },
  },
});
                                             
                                      
                                                                       

export const Order = model("sales:order", {
  label: "Sales order",
  help: "A quotation, and once confirmed, an order to deliver and invoice",
  display: "number",
  order: "ordered_at desc, number",

  fields: {
    number: f.string("Number").help("Reference given when the order is confirmed").pii(false).readonly().index().max(32).sequence({
      format: "ORD-{yy}{month}-{n:4}",
      reset: "month",
      scope: ["company"],
      date: "quoted_on",
      assign: { when: { state: ["confirmed"] } },
    }),
    customer: f.ref("contacts:contact", "Customer").help("Contact the order is for").required().subject("anonymise"),
    state: f.enum("State", { draft: "Quotation", confirmed: "Confirmed", cancelled: "Cancelled" }).help("Where the order is in its life").default("draft"),
    ordered_at: f.datetime("Ordered at").help("When the customer confirmed").pii(false),
    currency: f.ref("base:currency", "Currency").help("Currency of every amount on the order").required(),
    lines: f.children("sales:order_line", "Lines").help("What is sold").inverse("order"),
    total: f.money("Total").help("Sum of the line amounts").computed(),
    salesperson: f.ref("base:user", "Salesperson").help("User who sells"),
    terms: f.text("Terms").help("Terms printed on the quotation").pii(false),
    cancel_reason: f.text("Cancel reason").help("Why the order was cancelled").pii(false).readonly(),
    quoted_on: f.date("Quoted on").help("Date of the quotation").pii(false),
    company: f.ref("base:company", "Company").help("Company selling; each numbers its orders on its own"),
  },

  capabilities: { history: true, search: ["number"], analytics: true },

  computes: {
    /** The sum of the line amounts, cut to the decimals of the order's currency. */
    total: { formula: (o) => o.lines.sum((l) => l.amount).round("currency") },
  },

  defaults: {
    /** A new quotation is dated today, in the user's time zone. */
    quoted_on: { get: (ctx) => ctx.today },
  },

  checks: {
    total_positive: { where: (o) => o.total.gte(0), message: "The total cannot be negative" },
    /** The total may not exceed the customer's credit limit, when the customer has one. */
    within_credit_limit: {
      uses: (o) => [o.total, o.customer.credit_limit],
      test(order) {
        const max = order.customer.credit_limit;
        if (max === null || order.total === null || compare(order.total, max) <= 0) return true;
        return `The total ${order.total} is above the customer's credit limit of ${max}`;
      },
      field: "total",
      message: "The total stays within the customer's credit limit",
    },
  },

  actions: {
    /** Orders past the quotation stage are named, not changed: by number, or by id while unnumbered. */
    confirm: {
      label: "Confirm",
      help: "Turns the selected quotations into confirmed orders",
      ai: "confirm",
      roles: ["user"],
      uses: (o) => [o.state, o.number],
      writes: ["state", "ordered_at"],
      batch(orders, ctx) {
        const skipped           = [];
        for (const order of orders) {
          if (order.state !== "draft") {
            skipped.push(order.number ?? `order ${order.id}`);
            continue;
          }
          order.state = "confirmed";
          order.ordered_at = ctx.now;
        }
        if (skipped.length > 0) ctx.message(`Already past the quotation stage: ${skipped.join(", ")}`);
      },
    },
    /** Orders already cancelled are named, not changed; the caller's reason is kept on each. */
    cancel: {
      label: "Cancel",
      help: "Cancels the selected orders and records why",
      ai: "confirm",
      roles: ["user"],
      uses: (o) => [o.state, o.number],
      writes: ["state", "cancel_reason"],
      params: { reason: f.text("Reason").help("Why the orders are cancelled, kept on each order").pii(false).required() },
      batch(orders, ctx) {
        const skipped           = [];
        const reason = ctx.args["reason"];
        for (const order of orders) {
          if (order.state === "cancelled") {
            skipped.push(order.number ?? `order ${order.id}`);
            continue;
          }
          order.state = "cancelled";
          order.cancel_reason = typeof reason === "string" ? reason : null;
        }
        if (skipped.length > 0) ctx.message(`Already cancelled: ${skipped.join(", ")}`);
      },
    },
    /** Mails the quotation (`mail/quote_sent`) after commit; the key makes a repeated click send nothing new, and a revised quotation (another date or total) goes out again. */
    send_quote: {
      label: "Send quotation",
      help: "Mails the quotation to the customer",
      ai: "confirm",
      records: "one",
      roles: ["user"],
      when: (o) => o.state.is("draft"),
      uses: (o) => [o.quoted_on, o.total],
      sends: ["quote_sent"],
      run(order, ctx) {
        ctx.after.mail("sales:quote_sent", order, { key: `quote:${order.id}:${order.quoted_on}:${order.total}` });
      },
    },
    /** Runs only on cancelled orders (`when`): any other is refused, so nothing is reopened twice. */
    reopen: {
      label: "Back to quotation",
      help: "Puts the selected cancelled orders back to quotations and clears the reason",
      ai: "confirm",
      roles: ["user"],
      when: (o) => o.state.is("cancelled"),
      writes: ["state", "cancel_reason"],
      run(order) {
        order.state = "draft";
        order.cancel_reason = null;
      },
    },
    /** A draft copy of the order and its lines, opened once made: in front by default, or in a dialog (decisions 4.5). */
    duplicate: {
      label: "Duplicate",
      help: "Makes a quotation with the order's customer, terms and lines, and opens it",
      ai: "confirm",
      records: "one",
      roles: ["user"],
      target: ["current", "new"],
      uses: (o) => [o.customer, o.currency, o.salesperson, o.company, o.terms, o.lines.description, o.lines.quantity, o.lines.price],
      run(order, ctx) {
        const copy = ctx.create("sales:order", { customer: order.customer, currency: order.currency, salesperson: order.salesperson, company: order.company, terms: order.terms });
        for (const line of order.lines) ctx.create("sales:order_line", { order: copy, description: line.description, quantity: line.quantity, price: line.price });
        ctx.open({ record: copy });
      },
    },
  },

  access: {
    can: { user: ["read", "create", "update"], manager: "all" },
    rules: {
      /** Salespeople see and edit their own orders. */
      own_orders: { roles: ["user"], ops: ["read", "update"], where: (o, me) => o.salesperson.is(me.user) },
      /** Confirmed orders are never deleted. */
      confirmed_kept: { restrict: true, ops: ["delete"], where: (o) => o.state.isNot("confirmed") },
    },
  },
});

/** The nightly schedule `expire_quotations` (schedules.ts): cancels the old quotations it was given, saying why. */
export function expireQuotations(batch       )           {
  const ids = batch.cols["id"]                 ;
  const state = batch.cols["state"]              ;
  const ops            = [];
  for (let i = 0; i < batch.length; i += 1) {
    if (state[i] === "draft") {
      ops.push({ op: "update", model: "sales:order", id: String(ids[i]), values: { state: "cancelled", cancel_reason: "Expired: quoted more than 30 days ago" } });
    }
  }
  return ops.length === 0 ? { ops } : { ops, messages: [`Expired ${ops.length} quotation(s)`] };
}
                                      

export const OrderLine = model("sales:order_line", {
  label: "Order line",
  help: "One thing sold on an order",

  fields: {
    order: f.ref("sales:order", "Order").help("Order the line belongs to").required().onDelete("cascade"),
    description: f.text("Description").help("What is sold, as printed").pii(false).required(),
    quantity: f.decimal("Quantity", 16, 4).help("How many units").default("1"),
    price: f.decimal("Unit price", 16, 4).help("Price of one unit"),
    amount: f.decimal("Amount", 16, 2).help("Quantity times unit price").computed(),
  },

  computes: {
    /** Quantity times unit price, rounded half away from zero to cents. */
    amount: { formula: (l) => l.quantity.times(l.price, 2) },
  },

  checks: {
    quantity_positive: { where: (l) => l.quantity.gt(0), message: "The quantity must be above zero" },
  },

  access: {
    can: { user: "all" },
    /** A line is the order's: reading one needs reading its order, changing one needs changing it. */
    follow: "order",
  },
});
const __znS = __znRecords.frozenJson("[{\"k\":\"money\"},{\"lines\":{\"k\":\"children\",\"s\":{\"amount\":{\"k\":\"decimal\"}},\"a\":[\"description\",\"order\",\"price\",\"quantity\"]},\"currency\":{\"k\":\"ref\",\"s\":{\"decimals\":{\"k\":\"int\"}},\"a\":[\"code\",\"rounding\"]}},{\"op\":\"round\",\"args\":[{\"op\":\"sum\",\"path\":\"lines\",\"of\":{\"field\":\"amount\"}}],\"scale\":\"currency\"},{\"decimals\":\"currency.decimals\"},{\"k\":\"date\"},{\"total\":{\"k\":\"money\"},\"customer\":{\"k\":\"ref\",\"s\":{\"credit_limit\":{\"k\":\"decimal\"}},\"a\":[\"birthday\",\"company\",\"email\",\"extra\",\"kind\",\"name\",\"notes\",\"orders\",\"owner\",\"parent\",\"people\",\"phone\",\"photo\",\"tags\",\"tax_number\",\"website\"]}},[\"cancel_reason\",\"company\",\"currency\",\"lines\",\"number\",\"ordered_at\",\"quoted_on\",\"salesperson\",\"state\",\"terms\"],{\"state\":{\"k\":\"enum\"},\"number\":{\"k\":\"string\"}},{\"number\":{\"k\":\"string\",\"w\":true},\"customer\":{\"k\":\"ref\",\"w\":true,\"t\":\"contacts:contact\"},\"state\":{\"k\":\"enum\",\"w\":true},\"ordered_at\":{\"k\":\"datetime\",\"w\":true},\"currency\":{\"k\":\"ref\",\"w\":true,\"t\":\"base:currency\"},\"lines\":{\"k\":\"children\",\"w\":true,\"t\":\"sales:order_line\",\"inv\":\"order\"},\"total\":{\"k\":\"money\"},\"salesperson\":{\"k\":\"ref\",\"w\":true,\"t\":\"base:user\"},\"terms\":{\"k\":\"text\",\"w\":true},\"cancel_reason\":{\"k\":\"text\",\"w\":true},\"quoted_on\":{\"k\":\"date\",\"w\":true},\"company\":{\"k\":\"ref\",\"w\":true,\"t\":\"base:company\"}},{\"writes\":[\"ordered_at\",\"state\"]},{\"state\":{\"k\":\"enum\"},\"number\":{\"k\":\"string\"}},{\"number\":{\"k\":\"string\",\"w\":true},\"customer\":{\"k\":\"ref\",\"w\":true,\"t\":\"contacts:contact\"},\"state\":{\"k\":\"enum\",\"w\":true},\"ordered_at\":{\"k\":\"datetime\",\"w\":true},\"currency\":{\"k\":\"ref\",\"w\":true,\"t\":\"base:currency\"},\"lines\":{\"k\":\"children\",\"w\":true,\"t\":\"sales:order_line\",\"inv\":\"order\"},\"total\":{\"k\":\"money\"},\"salesperson\":{\"k\":\"ref\",\"w\":true,\"t\":\"base:user\"},\"terms\":{\"k\":\"text\",\"w\":true},\"cancel_reason\":{\"k\":\"text\",\"w\":true},\"quoted_on\":{\"k\":\"date\",\"w\":true},\"company\":{\"k\":\"ref\",\"w\":true,\"t\":\"base:company\"}},{\"writes\":[\"cancel_reason\",\"state\"]},{\"quoted_on\":{\"k\":\"date\"},\"total\":{\"k\":\"money\"}},{\"number\":{\"k\":\"string\",\"w\":true},\"customer\":{\"k\":\"ref\",\"w\":true,\"t\":\"contacts:contact\"},\"state\":{\"k\":\"enum\",\"w\":true},\"ordered_at\":{\"k\":\"datetime\",\"w\":true},\"currency\":{\"k\":\"ref\",\"w\":true,\"t\":\"base:currency\"},\"lines\":{\"k\":\"children\",\"w\":true,\"t\":\"sales:order_line\",\"inv\":\"order\"},\"total\":{\"k\":\"money\"},\"salesperson\":{\"k\":\"ref\",\"w\":true,\"t\":\"base:user\"},\"terms\":{\"k\":\"text\",\"w\":true},\"cancel_reason\":{\"k\":\"text\",\"w\":true},\"quoted_on\":{\"k\":\"date\",\"w\":true},\"company\":{\"k\":\"ref\",\"w\":true,\"t\":\"base:company\"}},{\"sends\":[\"sales:quote_sent\"]},{},{\"number\":{\"k\":\"string\",\"w\":true},\"customer\":{\"k\":\"ref\",\"w\":true,\"t\":\"contacts:contact\"},\"state\":{\"k\":\"enum\",\"w\":true},\"ordered_at\":{\"k\":\"datetime\",\"w\":true},\"currency\":{\"k\":\"ref\",\"w\":true,\"t\":\"base:currency\"},\"lines\":{\"k\":\"children\",\"w\":true,\"t\":\"sales:order_line\",\"inv\":\"order\"},\"total\":{\"k\":\"money\"},\"salesperson\":{\"k\":\"ref\",\"w\":true,\"t\":\"base:user\"},\"terms\":{\"k\":\"text\",\"w\":true},\"cancel_reason\":{\"k\":\"text\",\"w\":true},\"quoted_on\":{\"k\":\"date\",\"w\":true},\"company\":{\"k\":\"ref\",\"w\":true,\"t\":\"base:company\"}},{\"writes\":[\"cancel_reason\",\"state\"]},{\"customer\":{\"k\":\"ref\",\"a\":[\"birthday\",\"company\",\"credit_limit\",\"email\",\"extra\",\"kind\",\"name\",\"notes\",\"orders\",\"owner\",\"parent\",\"people\",\"phone\",\"photo\",\"tags\",\"tax_number\",\"website\"]},\"currency\":{\"k\":\"ref\",\"a\":[\"code\",\"decimals\",\"rounding\"]},\"salesperson\":{\"k\":\"ref\",\"a\":[\"active\",\"companies\",\"company\",\"login\",\"name\",\"roles\",\"tz\"]},\"company\":{\"k\":\"ref\",\"a\":[\"name\"]},\"terms\":{\"k\":\"text\"},\"lines\":{\"k\":\"children\",\"s\":{\"description\":{\"k\":\"text\"},\"quantity\":{\"k\":\"decimal\"},\"price\":{\"k\":\"decimal\"}},\"a\":[\"amount\",\"order\"]}},{\"number\":{\"k\":\"string\",\"w\":true},\"customer\":{\"k\":\"ref\",\"w\":true,\"t\":\"contacts:contact\"},\"state\":{\"k\":\"enum\",\"w\":true},\"ordered_at\":{\"k\":\"datetime\",\"w\":true},\"currency\":{\"k\":\"ref\",\"w\":true,\"t\":\"base:currency\"},\"lines\":{\"k\":\"children\",\"w\":true,\"t\":\"sales:order_line\",\"inv\":\"order\"},\"total\":{\"k\":\"money\"},\"salesperson\":{\"k\":\"ref\",\"w\":true,\"t\":\"base:user\"},\"terms\":{\"k\":\"text\",\"w\":true},\"cancel_reason\":{\"k\":\"text\",\"w\":true},\"quoted_on\":{\"k\":\"date\",\"w\":true},\"company\":{\"k\":\"ref\",\"w\":true,\"t\":\"base:company\"}},{\"targets\":[\"current\",\"new\"]},{\"k\":\"decimal\"},{\"quantity\":{\"k\":\"decimal\"},\"price\":{\"k\":\"decimal\"}},{\"op\":\"mul\",\"args\":[{\"field\":\"quantity\"},{\"field\":\"price\"}],\"scale\":2}]");
const __znE1 = __znRuntime.entry("sales:order", "defaults", "quoted_on", "get");
const __znE2 = __znRuntime.entry("sales:order", "checks", "within_credit_limit", "test");
const __znE3 = __znRuntime.entry("sales:order", "actions", "confirm", "batch");
const __znE4 = __znRuntime.entry("sales:order", "actions", "cancel", "batch");
const __znE5 = __znRuntime.entry("sales:order", "actions", "send_quote", "run");
const __znE6 = __znRuntime.entry("sales:order", "actions", "reopen", "run");
const __znE7 = __znRuntime.entry("sales:order", "actions", "duplicate", "run");
export function sales$order$compute$total(batch) {
  return __znRecords.formula(__znS[2], "total", __znS[0], __znS[1], batch, __znDecimal, __znS[3]);
}
export function sales$order$default$quoted_on(batch, params) {
  return __znRecords.defaults((c) => __znE1.get(c), "quoted_on", __znS[4], batch, params);
}
export function sales$order$check$within_credit_limit(batch, params) {
  return __znRecords.check((r, c) => __znE2.test(r, c), "The total stays within the customer's credit limit", "total", __znS[5], batch, params, __znS[6]);
}
export function sales$order$action$confirm(batch, params) {
  return __znRecords.action((rs, c) => __znE3.batch(rs, c), true, "sales:order", __znS[7], __znS[8], batch, params, __znS[9]);
}
export function sales$order$action$cancel(batch, params) {
  return __znRecords.action((rs, c) => __znE4.batch(rs, c), true, "sales:order", __znS[10], __znS[11], batch, params, __znS[12]);
}
export function sales$order$action$send_quote(batch, params) {
  return __znRecords.action((r, c) => __znE5.run(r, c), false, "sales:order", __znS[13], __znS[14], batch, params, __znS[15]);
}
export function sales$order$action$reopen(batch, params) {
  return __znRecords.action((r, c) => __znE6.run(r, c), false, "sales:order", __znS[16], __znS[17], batch, params, __znS[18]);
}
export function sales$order$action$duplicate(batch, params) {
  return __znRecords.action((r, c) => __znE7.run(r, c), false, "sales:order", __znS[19], __znS[20], batch, params, __znS[21]);
}
export function sales$order_line$compute$amount(batch) {
  return __znRecords.formula(__znS[24], "amount", __znS[22], __znS[23], batch, __znDecimal);
}
