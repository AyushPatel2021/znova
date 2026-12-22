// `InternalError` is the class QuickJS-ng makes uncatchable; logic never holds it, nor an instance of it.
// Loading runs an async function that hits the engine's string length limit after an `await`, in a job:
// neither its `finally` nor a rejection handler runs, so no caught engine error hands over a constructor.
const seen = [];

async function late() {
  await null;
  let s = "x".repeat(1 << 20);
  try {
    for (;;) s = s + s;
  } finally {
    seen.push("finally");
  }
}

late().then(
  () => seen.push("resolved"),
  (e) => seen.push(`rejected ${e && e.constructor && e.constructor.name}`),
);

export function probe() {
  const hidden = [];
  for (const name of Object.getOwnPropertyNames(globalThis)) {
    const value = globalThis[name];
    if (value === null || (typeof value !== "object" && typeof value !== "function")) continue;
    for (const key of Object.getOwnPropertyNames(value)) {
      if (key === "InternalError") hidden.push(`${name}.${key}`);
    }
  }
  return {
    global: typeof InternalError,
    on_global: "InternalError" in globalThis,
    seen,
    hidden,
  };
}
