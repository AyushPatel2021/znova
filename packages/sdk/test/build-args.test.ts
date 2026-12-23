// zn-build's command line (`cli/build.ts` `parseArgs`): folders, decisions and flags, and what it refuses.

import assert from "node:assert/strict";
import { test } from "node:test";

import { HELP, parseArgs } from "../src/cli/build.ts";

test("zn-build arguments", () => {
  assert.equal(parseArgs(["--help"]), undefined);
  assert.match(HELP, /^usage: zn-build <module-dir>/);
  const args = parseArgs(["mod", "--rename", "crm:lead=crm:deal", "--rename", "crm:deal.fee=crm:deal.amount", "--retire", "crm:deal.notes", "--frozen"]);
  assert.deepEqual(args?.decisions.renames, new Map([["crm:lead", "crm:deal"], ["crm:deal.fee", "crm:deal.amount"]]));
  assert.deepEqual(args?.decisions.retires, new Set(["crm:deal.notes"]));
  assert.equal(args?.frozen, true);
  assert.equal(args?.rebuild, false);
  assert.equal(parseArgs(["a", "--rebuild"])?.rebuild, true);
  assert.throws(() => parseArgs([]), /no module folder given/);
  assert.deepEqual(parseArgs(["a", "--frozen", "b"])?.dirs, ["a", "b"]);
  assert.throws(() => parseArgs(["a", "--rename"]), /--rename needs a value/);
  assert.throws(() => parseArgs(["a", "--rename", "x"]), /is not OLD=NEW/);
  assert.throws(() => parseArgs(["a", "--rename", "crm:lead.fee=crm:deal.fee"]), /moves a field to another model/);
  assert.throws(() => parseArgs(["a", "--force"]), /unknown option --force/);
});
