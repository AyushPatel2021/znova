// The `mail/` folder of a module (decisions 4 "Mail definitions"): one folder per mail definition,
// named after it, holding exactly `<name>.ts` (the `mail(...)` definition), `<name>.html` (the body) and
// `<name>.css` (its styles), plus an optional `<name>.txt` (a text part written by hand, decisions 7.24) and
// an optional `<name>.test.ts`. Read by the sandbox to know which files
// to load and again by the build, which trusts neither the sandbox's list nor its definitions.

import { existsSync, lstatSync, readdirSync } from "node:fs";
import { join } from "node:path";

import { CODES, DefinitionError, SNAKE } from "./errors.ts";

const LAYOUT_FIX = "keep one folder per mail in mail/, named after it, with <name>.ts, <name>.html and <name>.css, an optional <name>.txt and an optional <name>.test.ts";

function layout(why: string): DefinitionError {
  return new DefinitionError(why, LAYOUT_FIX, CODES.mailFiles);
}

/** The mail folders of the module folder `dir`, sorted; each checked to hold exactly its three files and the optional ones. */
export function mailFolders(dir: string): string[] {
  const root = join(dir, "mail");
  if (!existsSync(root)) return [];
  const names: string[] = [];
  for (const name of readdirSync(root).sort()) {
    if (!lstatSync(join(root, name)).isDirectory()) throw layout(`mail/${name} is a file`);
    if (!SNAKE.test(name)) throw layout(`mail/${name} is not a snake_case folder name`);
    const files = readdirSync(join(root, name)).sort();
    const wanted = [`${name}.css`, `${name}.html`, `${name}.ts`];
    const missing = wanted.filter((f) => !files.includes(f));
    if (missing.length > 0) throw layout(`mail/${name} has no ${missing.join(", ")}`);
    const optional = [`${name}.test.ts`, `${name}.txt`];
    const extra = files.filter((f) => !wanted.includes(f) && !optional.includes(f));
    if (extra.length > 0) throw layout(`mail/${name} holds ${extra.join(", ")}, which a mail folder does not have`);
    for (const f of [...wanted, ...optional.filter((f) => files.includes(f))]) if (!lstatSync(join(root, name, f)).isFile()) throw layout(`mail/${name}/${f} is not a file`);
    names.push(name);
  }
  return names;
}

/**
 * Every mail folder of `dir` produced its definition in the template the sandbox reported, and nothing
 * else did: the ids are exactly `<module>:<folder>`. A mismatch is ZN-M036, as for model files.
 */
export function requireMailFiles(dir: string, module: string, mails: readonly { readonly id: string }[]): void {
  const want = mailFolders(dir).map((n) => `${module}:${n}`);
  const got = mails.map((m) => m.id).sort();
  if (JSON.stringify(want) !== JSON.stringify(got)) {
    throw new DefinitionError(
      `the sandbox reported mails ${got.join(", ") || "(none)"} for the folders ${want.join(", ") || "(none)"}`,
      "a definition changed what the build reports; remove the code that does it",
      CODES.evaluation,
    );
  }
}
