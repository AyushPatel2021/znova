// `defineModule` refuses a module name that is not snake_case, holds `__`, or is reserved (`zn`, `zn_*`,
// `pg`, `pg_*`), as `zn check` does.

import assert from "node:assert/strict";
import { test } from "node:test";

import { defineModule } from "../src/module.ts";

const def = (name: string) => ({ name, version: "0.1.0", framework: "^0.1", label: "L", summary: "S" });

test("reserved module names are refused with ZN-M165", () => {
  for (const name of ["zn", "zn_x", "pg", "pg_x"]) {
    assert.throws(() => defineModule(def(name)), /ZN-M165: module name .* is reserved/, name);
  }
});

test("names that only look like the reserved ones are accepted", () => {
  for (const name of ["znx", "z_n", "pgx", "crm"]) assert.equal(defineModule(def(name)).name, name);
});

test("a bad case or a double underscore is refused", () => {
  assert.throws(() => defineModule(def("Crm")), /is not snake_case/);
  assert.throws(() => defineModule(def("a__b")), /contains "__"/);
});
