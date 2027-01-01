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
const { parseDate } = (() => {



























const FIRST = -719_162;
const LAST = 2_932_896;
const DAY_SECONDS = 86_400;
const DAY_MILLIS = 86_400_000;


const RangeErrorOf = RangeError;
const { isInteger, isSafeInteger, isFinite: finite } = Number;
const { floor } = Math;
const callOf = Function.prototype.call;
const bindOf = Function.prototype.bind;

function uncurry                           (method                            )                             {
  return bindOf.call(callOf, method)                              ;
}
const exec = uncurry(RegExp.prototype.exec)                                                             ;
const slice = uncurry(String.prototype.slice)                                                         ;
const padStart = uncurry(String.prototype.padStart)                                                          ;






function checked(day     , fn        )      {
  if (!isInteger(day)) throw new RangeErrorOf(`${fn}: a date is a whole number of days since 1970-01-01`);
  if (day < FIRST || day > LAST) throw new RangeErrorOf(`${fn}: the date is outside the years 1 to 9999`);
  return day;
}


function civil(day     )         {
  const z = day + 719_468;
  const era = (z / 146_097) | 0;
  const doe = z - era * 146_097;
  const yoe = ((doe - ((doe / 1460) | 0) + ((doe / 36_524) | 0) - ((doe / 146_096) | 0)) / 365) | 0;
  const doy = doe - (365 * yoe + (yoe >> 2) - ((yoe / 100) | 0));
  const mp = ((5 * doy + 2) / 153) | 0;
  const month = mp < 10 ? mp + 3 : mp - 9;
  return (yoe + era * 400 + (month <= 2 ? 1 : 0)) * 512 + month * 32 + (doy - (((153 * mp + 2) / 5) | 0) + 1);
}


function daysOf(year        , month        , day        )      {
  const y = month <= 2 ? year - 1 : year;
  const era = (y / 400) | 0;
  const yoe = y - era * 400;
  const doy = (((153 * (month > 2 ? month - 3 : month + 9) + 2) / 5) | 0) + day - 1;
  return era * 146_097 + yoe * 365 + (yoe >> 2) - ((yoe / 100) | 0) + doy - 719_468;
}


function lengthOf(year        , month        )         {
  if (month !== 2) return 30 + ((month + (month >> 3)) & 1);
  return year % 4 === 0 && (year % 100 !== 0 || year % 400 === 0) ? 29 : 28;
}




       function dateOf(year        , month        , day        )      {
  if (!isInteger(year) || !isInteger(month) || !isInteger(day) || year < 1 || year > 9999 || month < 1 || month > 12 || day < 1 || day > lengthOf(year, month)) {
    throw new RangeErrorOf("dateOf: there is no such day in the years 1 to 9999");
  }
  return daysOf(year, month, day);
}


       function yearOf(date     )         {
  return civil(checked(date, "yearOf")) >> 9;
}


       function monthOf(date     )         {
  return (civil(checked(date, "monthOf")) >> 5) & 15;
}


       function dayOf(date     )         {
  return civil(checked(date, "dayOf")) & 31;
}


       function weekdayOf(date     )         {
  return ((checked(date, "weekdayOf") - FIRST) % 7) + 1;
}


function thursday(day     )      {
  return day - ((day - FIRST) % 7) + 3;
}


       function isoWeekOf(date     )         {
  const day = thursday(checked(date, "isoWeekOf"));
  return (((day - daysOf(civil(day) >> 9, 1, 1)) / 7) | 0) + 1;
}


       function isoYearOf(date     )         {
  return civil(thursday(checked(date, "isoYearOf"))) >> 9;
}




       function addDays(date     , days        )      {
  checked(date, "addDays");
  if (!isSafeInteger(days)) throw new RangeErrorOf("addDays: the number of days is not whole");
  return checked(date + days, "addDays");
}






       function addMonths(date     , months        )      {
  const at = civil(checked(date, "addMonths"));
  if (!isSafeInteger(months)) throw new RangeErrorOf("addMonths: the number of months is not whole");
  const total = (at >> 9) * 12 + ((at >> 5) & 15) - 1 + months;
  if (total < 12 || total >= 120_000) throw new RangeErrorOf("addMonths: the date is outside the years 1 to 9999");
  const year = (total / 12) | 0;
  const month = total - year * 12 + 1;
  const day = at & 31;
  const length = lengthOf(year, month);
  return daysOf(year, month, day < length ? day : length);
}


       function daysBetween(from     , to     )         {
  return checked(to, "daysBetween") - checked(from, "daysBetween");
}





       function monthsBetween(from     , to     )         {
  const a = civil(checked(from, "monthsBetween"));
  const b = civil(checked(to, "monthsBetween"));
  const year = b >> 9;
  const month = (b >> 5) & 15;
  const months = (year - (a >> 9)) * 12 + month - ((a >> 5) & 15);
  const length = lengthOf(year, month);
  const reached = (a & 31) < length ? a & 31 : length;
  if (months > 0 && reached > (b & 31)) return months - 1;
  if (months < 0 && reached < (b & 31)) return months + 1;
  return months;
}




       function startOfWeek(date     )      {
  return thursday(checked(date, "startOfWeek")) - 3;
}


       function startOfMonth(date     )      {
  return date - (civil(checked(date, "startOfMonth")) & 31) + 1;
}


       function endOfMonth(date     )      {
  const at = civil(checked(date, "endOfMonth"));
  return date - (at & 31) + lengthOf(at >> 9, (at >> 5) & 15);
}


       function startOfQuarter(date     )      {
  const at = civil(checked(date, "startOfQuarter"));
  const month = (at >> 5) & 15;
  return daysOf(at >> 9, month - ((month - 1) % 3), 1);
}


       function endOfQuarter(date     )      {
  const at = civil(checked(date, "endOfQuarter"));
  const month = (at >> 5) & 15;
  const last = month - ((month - 1) % 3) + 2;
  return daysOf(at >> 9, last, lengthOf(at >> 9, last));
}


       function startOfYear(date     )      {
  return daysOf(civil(checked(date, "startOfYear")) >> 9, 1, 1);
}


       function endOfYear(date     )      {
  return daysOf(civil(checked(date, "endOfYear")) >> 9, 12, 31);
}



const DATE = /^\d{4}-\d{2}-\d{2}$/;
const INSTANT = /^\d{4}-\d{2}-\d{2}T(?:[01]\d|2[0-3]):[0-5]\d:[0-5]\d(?:\.\d{1,6})?(?:Z|[+-](?:[01]\d|2[0-3]):[0-5]\d)$/;


function dateAt(text        )             {
  const year = +slice(text, 0, 4);
  const month = +slice(text, 5, 7);
  const day = +slice(text, 8, 10);
  return year < 1 || month < 1 || month > 12 || day < 1 || day > lengthOf(year, month) ? null : daysOf(year, month, day);
}


       function parseDate(text        )             {
  return typeof text === "string" && exec(DATE, text) !== null ? dateAt(text) : null;
}


       function formatDate(date     )         {
  const at = civil(checked(date, "formatDate"));
  return `${padStart(`${at >> 9}`, 4, "0")}-${digits((at >> 5) & 15)}-${digits(at & 31)}`;
}


function digits(n        )         {
  return n < 10 ? `0${n}` : `${n}`;
}






       function parseInstant(text        )                 {
  if (typeof text !== "string" || exec(INSTANT, text) === null) return null;
  const date = dateAt(text);
  if (date === null) return null;

  const utc = text[text.length - 1] === "Z";
  const end = text.length - (utc ? 1 : 6);
  const offset = utc ? 0 : (+slice(text, end + 1, end + 3) * 60 + +slice(text, end + 4)) * (text[end] === "-" ? -60 : 60);
  let micros = end === 19 ? 0 : +slice(text, 20, end);
  for (let width = end - 20; width > 0 && width < 6; width += 1) micros *= 10;
  const seconds = date * DAY_SECONDS + +slice(text, 11, 13) * 3600 + +slice(text, 14, 16) * 60 + +slice(text, 17, 19) - offset;

  const instant = (seconds * 1_000_000 + micros) / 1000;

  return instant < FIRST * DAY_MILLIS || instant >= (LAST + 1) * DAY_MILLIS ? null : instant;
}







       function formatInstant(instant         )         {
  if (!finite(instant)) throw new RangeErrorOf("formatInstant: an instant is a number of milliseconds since 1970-01-01");


  const exact = (instant < 0 ? -instant : instant) * 1000;
  const whole = floor(exact);
  const rounded = exact - whole >= 0.5 ? whole + 1 : whole;
  const micros = instant < 0 ? -rounded : rounded;
  const seconds = floor(micros / 1_000_000);
  const date = floor(seconds / DAY_SECONDS);
  if (date < FIRST || date > LAST) throw new RangeErrorOf("formatInstant: the instant is outside the years 1 to 9999");
  const clock = seconds - date * DAY_SECONDS;
  let fraction = micros - seconds * 1_000_000;
  let text = `${formatDate(date)}T${digits((clock / 3600) | 0)}:${digits(((clock / 60) | 0) % 60)}:${digits(clock % 60)}`;
  if (fraction !== 0) {
    let width = 6;
    for (; fraction % 10 === 0; width -= 1) fraction /= 10;
    text += `.${padStart(`${fraction}`, width, "0")}`;
  }
  return `${text}Z`;
}
return __znHardener()({ parseDate });
})();
const { compare } = (() => {
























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
return __znHardener()({ compare });
})();
const __znRuntime = (() => {






const hardener = __znHardener;


       const BUNDLED = ["always", "extend", "f", "me", "model", "never", "today"]         ;






const { freeze, getOwnPropertyDescriptors, getPrototypeOf, hasOwn, values } = Object;
const isArray = Array.isArray;
const objectPrototype = Object.prototype;
const arrayPrototype = Array.prototype;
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

const sections = new Map                 ();

function keep(id        , def         )       {
  if (mapHas(sections, id)) throw new ErrorOf(`${id} is defined twice in the bundle`);
  freezeSections(def);
  mapSet(sections, id, def);
}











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
const { f, model } = __znRuntime;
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
// The layout store contract (decisions 4.1 part 2, 4.2 part 8): what `base:user_preference.panes` holds,
// one entry per screen keyed by the main view's name, and the bounds its write refuses. The client reads
// and writes layouts only in these shapes and prunes them with `pruneLayouts` before it saves; the check
// `panes_layout` of base:user_preference refuses any other value (`ZN-H422`), never cuts it, so a client
// that does not prune cannot grow the record.

                                            

/** Most device entries one screen keeps: the most recently used (decisions 4.2 part 8). */
export const DEVICES_PER_SCREEN = 8;

/** Days a device entry is kept unused: `pruneLayouts` drops one this many days old or older. */
export const DEVICE_UNUSED_DAYS = 90;

/** Longest device key, the id the client makes and keeps in the browser. */
export const DEVICE_KEY_MAX = 64;

/** Longest screen key, a view id `<module>:<name>`: a 63-byte module, `:` and a generated view's
 * 70-byte name (a 63-byte entity and `_search`, decisions 4.2 part 11.2). */
export const SCREEN_KEY_MAX = 134;

/** Longest field path a column or a sort term names (`name`, `customer.name`). */
export const FIELD_PATH_MAX = 255;

/** Longest key of a folded board column (an enum key, an id, a value of the grouping field). */
export const GROUP_KEY_MAX = 255;

/** Narrowest and widest column width kept, in CSS pixels. */
export const COLUMN_WIDTH_MIN = 16;
export const COLUMN_WIDTH_MAX = 4096;

/** Most columns one screen keeps. */
export const COLUMNS_PER_SCREEN = 256;

/** Most folded board columns one screen keeps. */
export const FOLDED_PER_SCREEN = 256;

/**
 * Most sort terms one screen keeps: the largest the server's `ZN_ORDER_TERMS` can be set to, so no setting
 * makes the layout refuse a sort a read accepts. The live limit is the read's to refuse (`ZN-H412`).
 */
export const SORT_TERMS_PER_SCREEN = 256;

/** How a list shows on one device: card rows or the table. */
                                             

/** A list column the user kept, in the order shown, with the width they gave it. */
                         
                         
                          
 

/** A sort term the user chose, as the manifest's order terms are written. */
                           
                         
                          
 

/** One device's choice for a screen, and the day it was last used (`YYYY-MM-DD`). */
                              
                                      
                        
 

/** What one screen keeps: its columns, its sort, a board's folded columns (`null` is the empty group), per device key the presentation. */
                               
                                       
                                      
                                               
                                                           
 

/** The whole value of `panes`: screen key to its layout. */
                                                             

const SCREEN_KEY = /^[a-z][a-z0-9_]*:[a-z][a-z0-9_]*$/;
const FIELD_PATH = /^[a-z][a-z0-9_]*(?:\.[a-z][a-z0-9_]*)*$/;
const DEVICE_KEY = /^[A-Za-z0-9_-]+$/;
const ENTRY_KEYS                    = ["columns", "sort", "folded", "devices"];
const COLUMN_KEYS                    = ["field", "width"];
const SORT_KEYS                    = ["field", "desc"];
const DEVICE_KEYS                    = ["presentation", "used"];

/** `true` when `value` is a JSON object (not an array, not null). */
function isObject(value         )                                             {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

/** The first key of `value` outside `allowed`, or `undefined`. */
function unknownKey(value                                   , allowed                   )                     {
  return Object.keys(value).find((key) => !allowed.includes(key));
}

/** The problem with a field path named at `where`, or `undefined`. */
function pathProblem(where        , field         )                     {
  if (typeof field !== "string") return `${where} names no field`;
  if (field.length > FIELD_PATH_MAX) return `${where} names a field path of ${field.length} characters; at most ${FIELD_PATH_MAX}`;
  return FIELD_PATH.test(field) ? undefined : `${where} names ${JSON.stringify(field)}, which is not a field path`;
}

function columnsProblem(screen        , columns         )                     {
  if (!Array.isArray(columns)) return `Screen ${screen}: columns is not a list`;
  if (columns.length > COLUMNS_PER_SCREEN) return `Screen ${screen} keeps ${columns.length} columns; at most ${COLUMNS_PER_SCREEN}`;
  const seen = new Set        ();
  for (const [i, column] of columns.entries()) {
    const where = `Screen ${screen}: column ${i + 1}`;
    if (!isObject(column)) return `${where} is not an object`;
    const extra = unknownKey(column, COLUMN_KEYS);
    if (extra !== undefined) return `${where} has an unknown key ${JSON.stringify(extra)}`;
    const field = column["field"];
    const bad = pathProblem(where, field);
    if (bad !== undefined) return bad;
    if (seen.has(field          )) return `${where} repeats the field ${field          }`;
    seen.add(field          );
    const width = column["width"];
    if (width !== undefined && !(Number.isInteger(width) && (width          ) >= COLUMN_WIDTH_MIN && (width          ) <= COLUMN_WIDTH_MAX)) {
      return `${where} has a width outside ${COLUMN_WIDTH_MIN} to ${COLUMN_WIDTH_MAX} whole pixels`;
    }
  }
  return undefined;
}

function sortProblem(screen        , sort         )                     {
  if (!Array.isArray(sort)) return `Screen ${screen}: sort is not a list`;
  if (sort.length > SORT_TERMS_PER_SCREEN) return `Screen ${screen} keeps ${sort.length} sort terms; at most ${SORT_TERMS_PER_SCREEN}`;
  const seen = new Set        ();
  for (const [i, term] of sort.entries()) {
    const where = `Screen ${screen}: sort term ${i + 1}`;
    if (!isObject(term)) return `${where} is not an object`;
    const extra = unknownKey(term, SORT_KEYS);
    if (extra !== undefined) return `${where} has an unknown key ${JSON.stringify(extra)}`;
    const field = term["field"];
    const bad = pathProblem(where, field);
    if (bad !== undefined) return bad;
    if (seen.has(field          )) return `${where} repeats the field ${field          }`;
    seen.add(field          );
    if (term["desc"] !== undefined && typeof term["desc"] !== "boolean") return `${where} has a desc that is not true or false`;
  }
  return undefined;
}

function foldedProblem(screen        , folded         )                     {
  if (!Array.isArray(folded)) return `Screen ${screen}: folded is not a list`;
  if (folded.length > FOLDED_PER_SCREEN) return `Screen ${screen} keeps ${folded.length} folded columns; at most ${FOLDED_PER_SCREEN}`;
  const seen = new Set               ();
  for (const [i, key] of folded.entries()) {
    const where = `Screen ${screen}: folded column ${i + 1}`;
    if (key !== null && typeof key !== "string") return `${where} is not a text key or null`;
    if (key !== null && key.length > GROUP_KEY_MAX) return `${where} has a key of ${key.length} characters; at most ${GROUP_KEY_MAX}`;
    if (seen.has(key)) return `${where} repeats a folded column`;
    seen.add(key);
  }
  return undefined;
}

function devicesProblem(screen        , devices         )                     {
  if (!isObject(devices)) return `Screen ${screen}: devices is not an object`;
  const keys = Object.keys(devices);
  if (keys.length > DEVICES_PER_SCREEN) {
    return `Screen ${screen} keeps ${keys.length} devices; at most ${DEVICES_PER_SCREEN}, the most recently used`;
  }
  for (const key of keys) {
    if (key.length > DEVICE_KEY_MAX) return `Screen ${screen} has a device key of ${key.length} characters; at most ${DEVICE_KEY_MAX}`;
    if (!DEVICE_KEY.test(key)) return `Screen ${screen} has a device key ${JSON.stringify(key)} outside letters, digits, _ and -`;
    const where = `Screen ${screen}: device ${key}`;
    const entry = devices[key];
    if (!isObject(entry)) return `${where} is not an object`;
    const extra = unknownKey(entry, DEVICE_KEYS);
    if (extra !== undefined) return `${where} has an unknown key ${JSON.stringify(extra)}`;
    if (entry["presentation"] !== "cards" && entry["presentation"] !== "table") return `${where} has a presentation other than cards or table`;
    const used = entry["used"];
    if (typeof used !== "string" || parseDate(used) === null) return `${where} has a used day that is not a date such as 2026-12-31`;
  }
  return undefined;
}

/**
 * `true` when `panes` is empty or a value of the layout store contract (`Layouts`), else the message saying
 * the first thing wrong: a screen key that is no view name, an unknown key, a malformed column, sort term,
 * folded column or device entry, a device key over `DEVICE_KEY_MAX`, or more than `DEVICES_PER_SCREEN`
 * devices, `COLUMNS_PER_SCREEN` columns, `SORT_TERMS_PER_SCREEN` sort terms or `FOLDED_PER_SCREEN` folded
 * columns on one screen, or a column or sort field given twice.
 */
export function layoutProblem(panes         )                {
  if (panes === null) return true;
  if (!isObject(panes)) return "The layouts are not an object of screens";
  for (const screen of Object.keys(panes)) {
    if (screen.length > SCREEN_KEY_MAX) return `A screen key has ${screen.length} characters; at most ${SCREEN_KEY_MAX}`;
    if (!SCREEN_KEY.test(screen)) return `The screen key ${JSON.stringify(screen)} is not a view name such as sales:order_list`;
    const entry = panes[screen];
    if (!isObject(entry)) return `Screen ${screen} is not an object`;
    const extra = unknownKey(entry, ENTRY_KEYS);
    if (extra !== undefined) return `Screen ${screen} has an unknown key ${JSON.stringify(extra)}`;
    const problem =
      (entry["columns"] === undefined ? undefined : columnsProblem(screen, entry["columns"])) ??
      (entry["sort"] === undefined ? undefined : sortProblem(screen, entry["sort"])) ??
      (entry["folded"] === undefined ? undefined : foldedProblem(screen, entry["folded"])) ??
      (entry["devices"] === undefined ? undefined : devicesProblem(screen, entry["devices"]));
    if (problem !== undefined) return problem;
  }
  return true;
}

/** Orders device entries for keeping: `device` first, then the most recently used, then by key. */
function keepOrder(device        )                                                                                   {
  return ([ka, a], [kb, b]) => {
    if (ka === device || kb === device) return ka === device ? -1 : 1;
    if (a.used !== b.used) return a.used > b.used ? -1 : 1;
    return ka < kb ? -1 : 1;
  };
}

/**
 * The screens of a stored `panes` value that keep the contract, each as it is; every other screen is left
 * out, and a value that is not an object of screens gives none. The client reads a stored value through this
 * (directly or through `pruneLayouts`): a screen it cannot use is absent, and the client writes a fresh entry
 * for it, replacing the stored one, never merging into it.
 */
export function cleanLayouts(panes         )          {
  if (!isObject(panes)) return {};
  return Object.fromEntries(Object.entries(panes).filter(([screen, layout]) => layoutProblem(Object.fromEntries([[screen, layout]])) === true))           ;
}

/**
 * `devices` pruned for `device` in use on `day` (the date `now`), or `undefined` when an entry is not an
 * object with a `used` date (the screen is then left to `cleanLayouts`).
 */
function prunedDevices(devices                                   , device        , day        , now        )                                      {
  const entries                          = [];
  for (const [key, entry] of Object.entries(devices)) {
    if (!isObject(entry) || typeof entry["used"] !== "string" || parseDate(entry["used"]) === null) return undefined;
    const used = entry["used"];
    entries.push([key, (used > day ? { ...entry, used: day } : entry)                          ]);
  }
  const kept = entries
    .filter(([key, entry]) => key === device || now - (parseDate(entry.used) ?? -Infinity) < DEVICE_UNUSED_DAYS)
    .sort(keepOrder(device))
    .slice(0, DEVICES_PER_SCREEN);
  return Object.fromEntries(kept);
}

/**
 * `panes` as the client saves it when `device` is in use on `day` (`YYYY-MM-DD`), after it set its own
 * device entry. On every screen a device `used` after `day` (a skewed clock) is taken as `day`, so it ages
 * from today and cannot hold a place for ever; the device entries used `DEVICE_UNUSED_DAYS` or more days
 * before `day` are dropped, and of the rest the `DEVICES_PER_SCREEN` most recently used are kept, `device`'s
 * own always among them. Then only the screens `cleanLayouts` keeps are returned, so the result always keeps
 * the contract; everything else is kept as it is. Throws when `day` is not a date.
 */
export function pruneLayouts(panes         , device        , day        )          {
  const now = parseDate(day);
  if (now === null) throw new Error(`${JSON.stringify(day)} is not a date such as 2026-12-31`);
  if (!isObject(panes)) return {};
  const pruned = Object.entries(panes).map(([screen, layout])                    => {
    if (!isObject(layout) || !isObject(layout["devices"])) return [screen, layout];
    const devices = prunedDevices(layout["devices"], device, day, now);
    return [screen, devices === undefined ? layout : { ...layout, devices }];
  });
  return cleanLayouts(Object.fromEntries(pruned));
}
                                      

const HEX_COLOUR = /^#[0-9a-fA-F]{6}$/;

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
    logo: f.file("Logo").help("Logo printed on the company's documents and mail").pii(false),
    color: f.string("Brand colour").help("Main colour of the company's documents and mail, as a hex colour such as #1f4e79").pii(false).max(7),
    accent: f.string("Accent colour").help("Second colour of the company's documents and mail, as a hex colour such as #c55a11").pii(false).max(7),
  },

  // Mail and reports take the logo and the colours from here (decisions 7.24 part 8).
  capabilities: { search: ["name"], brand: { logo: "logo", color: "color", accent: "accent" } },

  checks: {
    /** A brand colour is `#` and six hex digits, the only form a document writer uses. */
    color_format: {
      uses: (c) => [c.color],
      test: (c) => !c.color || HEX_COLOUR.test(c.color) || `${c.color} is not a hex colour such as #1f4e79`,
      field: "color",
      message: "The brand colour is a hex colour such as #1f4e79",
    },
    accent_format: {
      uses: (c) => [c.accent],
      test: (c) => !c.accent || HEX_COLOUR.test(c.accent) || `${c.accent} is not a hex colour such as #c55a11`,
      field: "accent",
      message: "The accent colour is a hex colour such as #c55a11",
    },
  },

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

  // The currency of every money amount (decisions 7.20 part 2): the framework reads the code, the decimals amounts
  // are cut to and the symbol from these fields.
  capabilities: { search: ["code", "name"], currency: { code: "code", decimals: "decimals", symbol: "symbol" } },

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

  // The user's language is read from their preferences (decisions 7.20 part 8): readable by its owner only, so the
  // framework reads that one field for a job or another user mailing them.
  principal: {
    login: "login",
    active: "active",
    roles: "roles.key",
    company: "company",
    companies: "companies",
    tz: "tz",
    language: { model: "base:user_preference", user: "user", path: "language.code" },
  },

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
    panes: f.json("Panes").help("Layout of each screen: list columns with their widths, sort, folded board columns, card rows or table per device; may name the records shown").pii(),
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
    /**
     * The layouts keep the layout store contract (`lib/layout.ts`, decisions 4.2 part 8): at most
     * DEVICES_PER_SCREEN device entries per screen, device keys within their bound, every entry in its
     * shape. Refused whole (ZN-H422), never cut.
     */
    panes_layout: { uses: (p) => [p.panes], test: (p) => layoutProblem(p.panes), field: "panes", message: "The layouts keep the layout store contract" },
  },

  access: {
    can: { user: "all" },
    rules: {
      /** Users see and change only their own preferences. */
      own_preferences: { roles: ["user"], ops: "all", where: (p, me) => p.user.is(me.user) },
    },
  },
});
const __znS = __znRecords.frozenJson("[{\"color\":{\"k\":\"string\"}},[\"accent\",\"country\",\"currency\",\"logo\",\"name\",\"parent\"],{\"accent\":{\"k\":\"string\"}},[\"color\",\"country\",\"currency\",\"logo\",\"name\",\"parent\"],{\"code\":{\"k\":\"string\"}},[\"currency\",\"name\"],{\"code\":{\"k\":\"string\"}},[\"active\",\"decimals\",\"name\",\"symbol\"],{\"decimals\":{\"k\":\"int\"}},[\"active\",\"code\",\"name\",\"symbol\"],{\"code\":{\"k\":\"string\"}},[\"active\",\"direction\",\"name\"],{\"k\":\"ref\"},{\"base\":{\"k\":\"bool\"},\"category\":{\"k\":\"ref\",\"a\":[\"name\"]},\"factor\":{\"k\":\"decimal\"}},[\"active\",\"base_of\",\"decimals\",\"name\",\"symbol\"],{\"factor\":{\"k\":\"decimal\"}},[\"active\",\"base\",\"base_of\",\"category\",\"decimals\",\"name\",\"symbol\"],{\"decimals\":{\"k\":\"int\"}},[\"active\",\"base\",\"base_of\",\"category\",\"factor\",\"name\",\"symbol\"],{\"company\":{\"k\":\"ref\",\"a\":[\"accent\",\"color\",\"country\",\"currency\",\"logo\",\"name\",\"parent\"]},\"companies\":{\"k\":\"ref_many\",\"a\":[\"accent\",\"color\",\"country\",\"currency\",\"logo\",\"name\",\"parent\"]}},[\"active\",\"login\",\"name\",\"roles\",\"tz\"],{\"login\":{\"k\":\"string\"}},[\"active\",\"companies\",\"company\",\"name\",\"roles\",\"tz\"],{\"k\":\"ref\"},{\"panes\":{\"k\":\"json\"}},[\"dock\",\"language\",\"user\",\"widgets\",\"windows\"]]");
const __znE0 = __znRuntime.entry("base:company", "checks", "color_format", "test");
const __znE1 = __znRuntime.entry("base:company", "checks", "accent_format", "test");
const __znE2 = __znRuntime.entry("base:country", "checks", "code_format", "test");
const __znE3 = __znRuntime.entry("base:currency", "checks", "code_format", "test");
const __znE4 = __znRuntime.entry("base:currency", "checks", "decimals_range", "test");
const __znE5 = __znRuntime.entry("base:language", "checks", "code_format", "test");
const __znE6 = __znRuntime.entry("base:unit", "computes", "base_of", "get");
const __znE7 = __znRuntime.entry("base:unit", "checks", "factor_positive", "test");
const __znE8 = __znRuntime.entry("base:unit", "checks", "decimals_range", "test");
const __znE9 = __znRuntime.entry("base:user", "checks", "company_allowed", "test");
const __znE10 = __znRuntime.entry("base:user", "checks", "login_sign_in_form", "test");
const __znE11 = __znRuntime.entry("base:user_preference", "defaults", "user", "get");
const __znE12 = __znRuntime.entry("base:user_preference", "checks", "panes_layout", "test");
export function base$company$check$color_format(batch, params) {
  return __znRecords.check((r, c) => __znE0.test(r, c), "The brand colour is a hex colour such as #1f4e79", "color", __znS[0], batch, params, __znS[1]);
}
export function base$company$check$accent_format(batch, params) {
  return __znRecords.check((r, c) => __znE1.test(r, c), "The accent colour is a hex colour such as #c55a11", "accent", __znS[2], batch, params, __znS[3]);
}
export function base$country$check$code_format(batch, params) {
  return __znRecords.check((r, c) => __znE2.test(r, c), "The ISO code is two capital letters", "code", __znS[4], batch, params, __znS[5]);
}
export function base$currency$check$code_format(batch, params) {
  return __znRecords.check((r, c) => __znE3.test(r, c), "The ISO code is three capital letters", "code", __znS[6], batch, params, __znS[7]);
}
export function base$currency$check$decimals_range(batch, params) {
  return __znRecords.check((r, c) => __znE4.test(r, c), "Decimals are from 0 to 6", "decimals", __znS[8], batch, params, __znS[9]);
}
export function base$language$check$code_format(batch, params) {
  return __znRecords.check((r, c) => __znE5.test(r, c), "The code is a BCP 47 language tag", "code", __znS[10], batch, params, __znS[11]);
}
export function base$unit$compute$base_of(batch) {
  return __znRecords.compute((r) => __znE6.get(r), "base_of", __znS[12], __znS[13], batch, __znS[14]);
}
export function base$unit$check$factor_positive(batch, params) {
  return __znRecords.check((r, c) => __znE7.test(r, c), "The factor is above zero", "factor", __znS[15], batch, params, __znS[16]);
}
export function base$unit$check$decimals_range(batch, params) {
  return __znRecords.check((r, c) => __znE8.test(r, c), "Decimals are from 0 to 6", "decimals", __znS[17], batch, params, __znS[18]);
}
export function base$user$check$company_allowed(batch, params) {
  return __znRecords.check((r, c) => __znE9.test(r, c), "The user's company is one of their companies", "company", __znS[19], batch, params, __znS[20]);
}
export function base$user$check$login_sign_in_form(batch, params) {
  return __znRecords.check((r, c) => __znE10.test(r, c), "The login is lower case, without spaces at either end", "login", __znS[21], batch, params, __znS[22]);
}
export function base$user_preference$default$user(batch, params) {
  return __znRecords.defaults((c) => __znE11.get(c), "user", __znS[23], batch, params);
}
export function base$user_preference$check$panes_layout(batch, params) {
  return __znRecords.check((r, c) => __znE12.test(r, c), "The layouts keep the layout store contract", "panes", __znS[24], batch, params, __znS[25]);
}
