// The Node pin's startup probe: started only by `sandbox.ts` (`probeSandbox`), under exactly the
// sandbox's flags and with a pipe on fd 3 as the sandbox has, before any module is evaluated. It tries
// each way module code was seen to open the result channel (fd 3) without `fs` or a binding (rev40i, on
// Node 26.8.2, and rev40j's TCP handle) and prints, as JSON on stdout, what became of each: "refused" only when the permission
// model refused it (ERR_ACCESS_DENIED); anything else ("allowed", or another failure) makes the parent
// refuse the build (ZN-M036). The route that reopens stdout runs last: if it is allowed, the report goes
// to fd 3 instead of stdout, and the parent refuses on both counts. It also reports each built-in named on its
// command line, those the sandbox's flags turn off (`sandbox.ts` `PROBE_ABSENT`, the one list), as "absent" or
// "present"; only "absent" passes, and a probe given no name reports nothing and fails, so the build refuses.
// No module code runs here.

import process from "node:process";

interface Handle {
  open(fd: number): unknown;
}
const stdout = process.stdout as unknown as {
  readonly constructor: new (options: object) => unknown;
  readonly _handle: Handle & { readonly constructor: new (type: number) => Handle };
};
const RESULT_FD = 3;
/** The built-ins that must be absent, from the build. */
const ABSENT = process.argv.slice(2);
if (ABSENT.length === 0) {
  process.stderr.write("the startup probe was given no built-in to find absent\n");
  process.exit(1);
}

const ROUTES: readonly (readonly [string, () => unknown])[] = [
  // A raw Pipe handle of stdout's own class (0: a plain pipe), opened on fd 3.
  ["pipe", () => new stdout._handle.constructor(0).open(RESULT_FD)],
  // A net.Socket (stdout's class) over fd 3.
  ["socket", () => new stdout.constructor({ fd: RESULT_FD, readable: false, writable: true })],
  // A TCP handle: the one a fresh net.Socket makes when asked to connect, opened on fd 3 (the
  // connection itself is refused, or never made: the socket is destroyed at once).
  ["tcp", () => new (tcpHandle())(0).open(RESULT_FD)],
  // stdout's own handle reopened on fd 3.
  ["reopen", () => stdout._handle.open(RESULT_FD)],
];

/** The TCP handle class, from a socket of stdout's class that was asked to connect. */
function tcpHandle(): new (type: number) => Handle {
  const socket = new stdout.constructor({}) as {
    on(event: string, listener: () => void): void;
    connect(options: object): void;
    destroy(): void;
    readonly _handle: { readonly constructor: new (type: number) => Handle } | null;
  };
  socket.on("error", () => {});
  try {
    socket.connect({ port: 9, host: "127.0.0.1" });
    const handle = socket._handle;
    if (handle === null) throw new Error("connect made no handle");
    return handle.constructor;
  } finally {
    socket.destroy();
  }
}

const report: Record<string, string> = {};
for (const name of ABSENT) report[name] = process.getBuiltinModule(`node:${name}`) === undefined ? "absent" : "present";
for (const [name, route] of ROUTES) {
  try {
    route();
    report[name] = "allowed";
  } catch (error) {
    const code = (error as { code?: unknown } | null)?.code;
    report[name] = code === "ERR_ACCESS_DENIED" ? "refused" : `failed (${String(code ?? error)})`;
  }
}
process.stdout.write(JSON.stringify(report), () => process.exit(0));
