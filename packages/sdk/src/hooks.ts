// The module loader hooks of the sandbox (`load.ts` registers them before any module code runs). They
// run in the module code's thread (off-thread hooks were rejected: decisions 4), after module code has
// run, so they touch nothing it could change: every URL they compare against is a string computed
// before module code runs (`ImportScope`), they work on strings with the frozen intrinsics only, resolve
// a relative specifier with the `URL` and hash with the SHA-256 captured at load (`primordials.ts`), and
// the globals they could reach are frozen too (`seal.ts` `sealGlobals`).
//
// They fail closed on the importing module: a file of the module folder may import only `@znova/sdk`,
// its libraries and `.ts` files of the folder that are not tests; the SDK's own sources and the
// `typescript` package may import built-ins, each other and the entry files `load.ts` named, and
// `bundle.ts` its one `data:` bundle; any other importer (a `data:` module, a URL of any other scheme or
// folder, none at all) is refused, and so is a resolved target outside that set, so no URL a module
// makes up reaches a built-in it may not use. A file of the folder loads only when its bytes hash as
// the parent's did when it checked them (`shadow.ts`), so what runs is what was checked. Names are
// tested decoded, as Node opens them (`lead.tes%74.ts` is a test file).

import type { Hooks } from "node:module";

import { CODES, DefinitionError } from "./errors.ts";
import { P } from "./primordials.ts";

/** Everything the hooks compare against, as plain strings computed before any module code runs. */
export interface ImportScope {
  /** The module folder's `file:` URL, ending in `/`. */
  readonly rootUrl: string;
  /** Folders of trusted code (the SDK's sources, the `typescript` package), as `file:` URLs ending in `/`. */
  readonly trusted: readonly string[];
  /** The module files `load.ts` imports itself (module.ts, models/*.ts, roles.ts, ...). */
  readonly entries: ReadonlySet<string>;
  /** Each file of the folder the parent checked (relative, `/`-separated) to the SHA-256 of its bytes. */
  readonly hashes: ReadonlyMap<string, string>;
  /** Each file the parent found Node could not load as it is (not UTF-8, not strippable, a syntax error), to why. */
  readonly unreadable: ReadonlyMap<string, { readonly reason: string; readonly fix: string }>;
  /** `@znova/sdk` and the SDK libraries module code may import, to their URLs. */
  readonly sdk: ReadonlyMap<string, string>;
  /** The one importer of a `data:` module (`bundle.ts`) and the prefix of the URL it imports. */
  readonly bundle: { readonly parent: string; readonly prefix: string };
  /** Files of the folder `module.ts` disables (relative, `/`-separated); read on every import. */
  readonly refused: () => ReadonlySet<string>;
  /** The error for an import a definition may not make. */
  readonly impure: (what: string) => DefinitionError;
}

type ResolveHook = NonNullable<Hooks["resolve"]>;
type LoadHook = NonNullable<Hooks["load"]>;

/** A file the definitions may load: `.ts` (never `.cts`, `.mts`, `.js`, `.json`, ...). */
const MODULE_FILE = /\.ts$/;
/**
 * Tests are never definitions: the copy leaves `tests/` out (`copy.ts`) and `shadow.ts` does not read a `.test.ts`, so
 * the definitions may not load them.
 */
const TEST_FILE = /^tests\/|\.test\.ts$/;

/** `url` without its query and fragment. */
function bare(url: string): string {
  const query = url.indexOf("?");
  const fragment = url.indexOf("#");
  const cut = query < 0 ? fragment : fragment < 0 ? query : query < fragment ? query : fragment;
  return cut < 0 ? url : url.slice(0, cut);
}

function within(url: string, folders: readonly string[]): boolean {
  return folders.some((folder) => url.startsWith(folder));
}

/** The `resolve` and `load` hooks for `scope` (see the file header). */
export function importHooks(scope: ImportScope): { readonly resolve: ResolveHook; readonly load: LoadHook } {
  const { rootUrl, trusted, entries, hashes, unreadable, sdk, bundle, refused, impure } = scope;
  const notTs = (from: string, specifier: string): DefinitionError =>
    new DefinitionError(
      `${from} imports ${JSON.stringify(specifier)}, which is not a .ts file`,
      "write module code in .ts files that import and export as ES modules; data goes in a .ts file that exports it",
      CODES.moduleFormat,
    );
  const testFile = (from: string, specifier: string): DefinitionError =>
    new DefinitionError(`${from} imports ${JSON.stringify(specifier)}, a test file`, "tests are never definitions: move what both need to a lib/ file", CODES.moduleFormat);
  const resolve: ResolveHook = (specifier, context, nextResolve) => {
    const parent = context.parentURL;
    if (parent === undefined) throw impure(`an import of ${JSON.stringify(specifier)} with no importing module`);
    if (parent.startsWith(rootUrl)) {
      const from = parent.slice(rootUrl.length);
      const known = sdk.get(specifier);
      if (known !== undefined) return { url: known, shortCircuit: true };
      // Decide on the target itself, before resolving: an import that leaves the folder is refused
      // whether or not the file exists.
      const target = specifier.startsWith(".") ? P.resolveUrl(specifier, parent) : undefined;
      if (target === undefined || !target.startsWith(rootUrl)) throw impure(`${from} importing ${JSON.stringify(specifier)}`);
      // A test is not in the copy, so resolving it would only say that no such file exists.
      if (TEST_FILE.test(bare(target).slice(rootUrl.length))) throw testFile(from, specifier);
      const resolved = nextResolve(specifier, context);
      const path = bare(resolved.url);
      if (!path.startsWith(rootUrl)) throw impure(`${from} importing ${JSON.stringify(specifier)}`);
      // Decided on the resolved file, decoded as Node opens it (query, fragment and path spelling
      // removed), so no way of writing the import reaches a test or a disabled file.
      const file = decodeURIComponent(path.slice(rootUrl.length));
      if (!MODULE_FILE.test(path) || !MODULE_FILE.test(file)) throw notTs(from, specifier);
      if (TEST_FILE.test(file)) throw testFile(from, specifier);
      if (refused().has(file)) {
        throw new DefinitionError(
          `${from} imports ${file}, which module.ts disables`,
          `take ${file} off disabled in module.ts, or remove the import while it is off`,
          CODES.disabledReference,
        );
      }
      return resolved;
    }
    if (within(parent, trusted)) {
      if (parent === bundle.parent && specifier.startsWith(bundle.prefix)) return nextResolve(specifier, context);
      const resolved = nextResolve(specifier, context);
      const url = resolved.url;
      if (url.startsWith("node:") || within(url, trusted) || entries.has(url)) return resolved;
      throw impure(`the SDK importing ${JSON.stringify(url.slice(0, 80))}`);
    }
    throw impure(`an import of ${JSON.stringify(specifier)} by ${JSON.stringify(parent.slice(0, 80))}`);
  };
  const load: LoadHook = (url, context, nextLoad) => {
    const path = bare(url);
    if (path.startsWith(rootUrl)) {
      const file = decodeURIComponent(path.slice(rootUrl.length));
      if (!MODULE_FILE.test(path) || !MODULE_FILE.test(file)) {
        throw new DefinitionError(`${file} is not a .ts file, so the definitions may not load it`, "write module code in .ts files that import and export as ES modules", CODES.moduleFormat);
      }
      if (TEST_FILE.test(file)) throw testFile(file, file);
      // A file the parent found Node cannot load as it is: refused with the parent's reason.
      const why = unreadable.get(file);
      if (why !== undefined) throw new DefinitionError(why.reason, why.fix, CODES.recordedCall);
      const loaded = nextLoad(url, context);
      // Never CommonJS: its `module.constructor._load` reaches every built-in module, past `resolve`.
      if (loaded.format !== "module-typescript") {
        throw new DefinitionError(
          `${file} would load as ${String(loaded.format)}, not as an ES module (a .ts file with no import or export runs as CommonJS)`,
          "give the file an import or an export (export {} for a file that only declares), and never use require or module",
          CODES.moduleFormat,
        );
      }
      // Exactly the bytes the parent read for the ZN-M092 check, or nothing: a file changed since, or
      // one the parent never read, is not loaded.
      const expected = hashes.get(file);
      const source = loaded.source;
      if (expected === undefined || source === undefined || source === null || P.sha256(source) !== expected) {
        throw new DefinitionError(
          `${file} is not the file the build checked (${expected === undefined ? "it was not read" : "its bytes changed"}), so the definitions may not load it`,
          "build again; nothing may change the module folder's copy while it is evaluated",
          CODES.evaluation,
        );
      }
      return loaded;
    }
    if (url.startsWith("node:") || within(path, trusted) || url.startsWith(bundle.prefix)) return nextLoad(url, context);
    throw impure(`loading ${JSON.stringify(url.slice(0, 80))}`);
  };
  return { resolve, load };
}
