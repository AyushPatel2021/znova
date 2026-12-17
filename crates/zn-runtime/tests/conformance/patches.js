// Appended to the sales bundle by the realm cases: module code that tries every way the reviews of the SDK
// glue found (rev23, rev23c) to change what the glue or the host reads, once at the bundle's top level
// (after the SDK libraries, the model files and the glue, before any call) and again at call time. Every
// attempt must be refused; `patches_at_load` and `patches_now` say, per attempt, `refused: <message>` or
// `applied`.
const bitmap = new Uint8Array(8);
const forged = () => "999.00";
const attempts = {
  // A value on Object.prototype answering a read of a key an object does not own (a column a batch's
  // `cols` or `valid` leaves out), assigned and defined.
  object_value: () => {
    Object.prototype.amount = bitmap;
  },
  object_value_defined: () => Object.defineProperty(Object.prototype, "quantity", { value: bitmap }),
  object_setter: () => Object.defineProperty(Object.prototype, "total", { get: forged, set() {} }),
  object_method: () => {
    Object.prototype.toString = forged;
  },
  // An index setter on Array.prototype, which every push into a fresh list and every `values[i] =` ran.
  array_index_setter: () => {
    for (let i = 0; i < 4; i += 1) Object.defineProperty(Array.prototype, String(i), { get: forged, set() {} });
  },
  // toJSON on the prototypes of what a write set holds.
  object_to_json: () => {
    Object.prototype.toJSON = () => ({ ops: [] });
  },
  array_to_json: () => {
    Array.prototype.toJSON = () => [];
  },
  bigint_to_json: () => {
    BigInt.prototype.toJSON = () => "1";
  },
  // A replaced or added global, by assignment, definition and Reflect.
  global_assigned: () => {
    globalThis.BigInt = forged;
  },
  global_defined: () => Object.defineProperty(globalThis, "JSON", { value: {} }),
  global_reflected: () => {
    if (!Reflect.set(globalThis, "Math", {})) throw new TypeError("Reflect.set answered false");
  },
  global_added: () => {
    globalThis.leak = 1;
  },
  // Statics and methods the libraries call, and the chain behind them.
  static_replaced: () => {
    Object.freeze = (value) => value;
  },
  method_replaced: () => {
    Array.prototype.push = () => 0;
  },
  iterator_replaced: () => {
    Array.prototype[Symbol.iterator] = function* () {};
  },
  map_get_replaced: () => {
    Map.prototype.get = () => undefined;
  },
  call_replaced: () => {
    Function.prototype.call = () => undefined;
  },
  string_method_replaced: () => {
    String.prototype.padStart = forged;
  },
  prototype_swapped: () => Object.setPrototypeOf(Array.prototype, null),
  // Engine state behind setters on Error.
  stack_hook: () => {
    Error.prepareStackTrace = () => "forged";
  },
  stack_limit: () => {
    Error.stackTraceLimit = 0;
  },
  // The setter that lets ordinary objects shadow a frozen prototype's member, called on a frozen built-in:
  // directly, and through Reflect.set with a frozen receiver. Without that setter there is nothing to
  // try, so the attempt reads "applied" and the case fails, instead of a missing setter passing for a
  // refusal.
  override_setter_on_builtin: () => {
    const setter = Object.getOwnPropertyDescriptor(Object.prototype, "toString").set;
    if (typeof setter !== "function") return;
    setter.call(Math, forged);
  },
  override_setter_reflected: () => {
    if (typeof Object.getOwnPropertyDescriptor(Object.prototype, "valueOf").set !== "function") return;
    if (!Reflect.set(Object.prototype, "valueOf", forged, Array.prototype)) throw new TypeError("Reflect.set answered false");
  },
};

function attemptAll() {
  const outcomes = {};
  for (const name of Object.keys(attempts)) {
    try {
      attempts[name]();
      outcomes[name] = "applied";
    } catch (error) {
      outcomes[name] = `refused: ${error.message}`;
    }
  }
  return outcomes;
}

const atLoad = attemptAll();

export function patches_at_load() {
  return atLoad;
}

export function patches_now() {
  return attemptAll();
}
