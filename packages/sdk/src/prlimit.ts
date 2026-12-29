// The limits every child process the build starts runs under (the sandbox children, `sandbox.ts`, and the
// parser of the module check, `shadow.ts`): `prlimit` from util-linux sets them and then runs this Node, so a
// child never starts with other limits or without them. Each caller names its own address space.

import { existsSync } from "node:fs";
import process from "node:process";

import { CODES, DefinitionError } from "./errors.ts";

const PRLIMIT_PATHS = ["/usr/bin/prlimit", "/bin/prlimit"];

/**
 * `prlimit` from util-linux, which caps a child's address space: the first of `paths` that exists (a test seam;
 * the build looks in `/usr/bin` and `/bin`). The build refuses to run without it (ZN-M036).
 */
export function prlimitPath(paths: readonly string[] = PRLIMIT_PATHS): string {
  const found = paths.find((path) => existsSync(path));
  if (found === undefined) {
    throw new DefinitionError(
      `prlimit was not found (looked in ${paths.join(", ")}); the build needs it to cap the memory of its child processes`,
      "install util-linux (Linux); other systems are not supported by zn-build yet",
      CODES.evaluation,
    );
  }
  return found;
}

/**
 * The whole `prlimit` argument list of a child of the build: its limits (`addressBytes` of address space, a
 * core limit of 0 and, when given, `dataBytes` of data, soft and hard), then this Node running `argv`. Every
 * spawn of the build is `prlimit` with this list. The data limit (`RLIMIT_DATA`) counts the private writable
 * memory a process maps, never the address space it only reserves (V8 and Go reserve gigabytes they never
 * use), so it bounds the memory a child uses where the address space cannot; V8 also sizes its heap from it.
 */
export function prlimitArgs(addressBytes: number, argv: readonly string[], dataBytes?: number): string[] {
  return [`--as=${String(addressBytes)}`, ...(dataBytes === undefined ? [] : [`--data=${String(dataBytes)}`]), "--core=0", "--", process.execPath, ...argv];
}
