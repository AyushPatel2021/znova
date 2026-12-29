// The file systems the ZN-M092 parser (`shadow-parse.ts`) gives TypeScript's compiler, in their own file so a test
// can hand the compiler exactly these (`test/shadow-host.test.ts`): the parser itself runs as a script.
//
// The compiler reads module sources and nothing else. Two lines, each enough alone:
// 1. The snapshot's request file system is a full one (`createFileSystem`), which the compiler treats as total:
//    a name not in it is missing, and the compiler does not look further.
// 2. The host file system the compiler is started with serves the same sources and nothing else: each callback
//    answers only for the names it serves and answers "missing" for every other name. No callback is, or
//    returns, `serverFS.useOS`, the answer that would send the compiler to the disk.
// TypeScript 7.0's virtual file system fell back to the disk for a name it did not hold; 7.1 replaced it with
// these request file systems.
//
// The seal also rests on what the parser asks for. The native compiler's callback file system has operations the
// JavaScript API cannot configure (appending to a file, changing its times), which most likely go to the disk;
// only emit, build, watch and tracing reach them. The parser asks for syntax trees and syntactic diagnostics only,
// never for any of those, and the next TypeScript upgrade must check this again, as it must check the callbacks.

import type { RawCompilerOptions } from "typescript/async";
import { createFileSystem, type FileSystemCallbacks, type FileSystemEntries, serverFS } from "typescript/fs";

/** What `sourcesOnly` gives the compiler: its host callbacks and the snapshot's request file system. */
export interface SourcesOnly {
  readonly host: FileSystemCallbacks;
  readonly request: ReturnType<typeof createFileSystem>;
}

/** `path` without a trailing slash, except the root itself. */
function trimmed(path: string): string {
  return path.length > 1 && path.endsWith("/") ? path.slice(0, -1) : path;
}

/** The folder holding `path` (absolute, forward slashes): `/` for a name at the root. */
function parentOf(path: string): string {
  const at = path.lastIndexOf("/");
  return at <= 0 ? "/" : path.slice(0, at);
}

/**
 * The compiler's file systems for `texts` (absolute virtual names, forward slashes, to their contents): both serve
 * these sources and nothing else, so no other file, on the disk or anywhere, can be read through them.
 */
export function sourcesOnly(texts: ReadonlyMap<string, string>): SourcesOnly {
  // Every folder above a source, each with the names directly inside it.
  const folders = new Map<string, { readonly files: Set<string>; readonly directories: Set<string> }>();
  const folder = (path: string): { readonly files: Set<string>; readonly directories: Set<string> } => {
    let entry = folders.get(path);
    if (entry === undefined) {
      entry = { files: new Set(), directories: new Set() };
      folders.set(path, entry);
      if (path !== "/") folder(parentOf(path)).directories.add(path.slice(path.lastIndexOf("/") + 1));
    }
    return entry;
  };
  for (const name of texts.keys()) folder(parentOf(name)).files.add(name.slice(name.lastIndexOf("/") + 1));
  const entries = (path: string): FileSystemEntries | undefined => {
    const entry = folders.get(trimmed(path));
    return entry === undefined ? undefined : { files: [...entry.files], directories: [...entry.directories], symlinks: undefined };
  };
  const host: FileSystemCallbacks = {
    directoryExists: (path) => folders.has(trimmed(path)),
    fileExists: (path) => texts.has(path),
    getAccessibleEntries: (path) => entries(path) ?? { files: [], directories: [], symlinks: undefined },
    readFile: (path) => texts.get(path),
    // Every served name is its own real path; there are no links.
    realpath: serverFS.identity,
    // A served name is a regular file or folder (`fileExists`, `directoryExists`); any other is missing.
    stat: serverFS.fakeStat,
    // The compiler writes nothing for a syntax read; should it try, the write goes nowhere.
    writeFile: serverFS.noop,
    removeFile: serverFS.noop,
  };
  return { host, request: createFileSystem([...texts]) };
}

/**
 * The compiler options of the parser's one program of every source (`shadow-parse.ts`, #920): its sources are
 * JavaScript modules (`.mjs`, stripped of their types) read for their syntax alone, so the compiler follows no import
 * or reference (`noResolve`) and loads no library or type package (`noLib`, `types`). A third line beside the two file
 * systems, each of which seals the compiler alone (`test/shadow-host.test.ts` proves both with resolution on).
 */
export const SYNTAX_OPTIONS: RawCompilerOptions = { allowJs: true, noResolve: true, noLib: true, types: [] };
