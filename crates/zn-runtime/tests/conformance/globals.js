// What logic can see of its environment.
export function names() {
  return Object.getOwnPropertyNames(globalThis).sort();
}

export function probes() {
  return {
    date: typeof Date,
    intl: typeof Intl,
    random: typeof Math.random,
    promise: typeof Promise,
    eval: typeof eval,
    performance: typeof performance,
    weak_ref: typeof WeakRef,
    shared: typeof SharedArrayBuffer,
  };
}

export function code_from_string() {
  return Function("return 1")();
}

export function set_global() {
  globalThis.leak = 1;
  return 1;
}

export async function later() {
  return 1;
}

export function read_in_compute() {
  return host.read("sales:order", [1], ["note"]);
}

// There is no module loader: `import()` only hands back a promise, and the job that would load the
// module never runs (calls run no pending jobs), so nothing is loaded and the promise never settles.
export function dynamic_import() {
  return import("./globals.js");
}

let imported = "never";

export function start_import() {
  import/**/("./globals.js").then(
    () => {
      imported = "loaded";
    },
    (error) => {
      imported = `refused: ${error.message}`;
    },
  );
  return imported;
}

export function import_state() {
  return imported;
}

export function import_meta() {
  return JSON.stringify(import.meta);
}
