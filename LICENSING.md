# Licensing

znova is a commercial platform with an open developer kit. The core is proprietary; the parts a module
developer builds against are open source under the Apache License 2.0, so anyone can write modules and sell
them on their own terms.

## What is under which license

| Part | Path | License |
|---|---|---|
| Core: server, engine, storage, install, jobs, sandbox, the `zn` operator CLI, first-party modules, tools, deployment, docs | everything not listed below | znova Commercial License (`LICENSE`) |
| Developer SDK: `defineModule` and the other definers, type definitions, the `zn-build` and `zn-types` developer commands, the published schemas | `packages/sdk/` | Apache-2.0 (`packages/sdk/LICENSE`, `packages/sdk/NOTICE`) |
| Module interfaces, example modules, shared test vectors | `spec/` (`*.schema.json`, `examples/`, `vectors/`, `upgrade/`) | Apache-2.0 (`spec/LICENSE`, `spec/NOTICE`) |
| Third-party material | named in `NOTICE` files and `DEPENDENCIES.md` | its own license, unchanged |

A directory with its own `LICENSE` file is under that license; everything else is under the root `LICENSE`.

### Boundary notes

- **The `zn` CLI is core.** `crates/zn-cli` links the server, install, database and jobs crates, so it stays
  under the commercial license. The developer commands a module author needs (`zn-build`, `zn-types`) are
  part of the SDK and are open. The `zn` commands for module authors (`new`, `check`, `test`) may later move
  into a crate of their own under Apache-2.0; until then they stay core.
- **First-party modules are core.** `modules/` (today `base`) is under the commercial license. The example
  modules in `spec/examples/` are open. Future premium business modules get their own licenses.
- **Built modules carry SDK code.** `zn-build` writes parts of the SDK's runtime into a module's `dist/`
  (also inside `modules/`). Those parts stay Apache-2.0 wherever they are copied (root `LICENSE` section
  1(b)), so a module shipped to others keeps the SDK's `LICENSE` and `NOTICE` with it.
- **The core may use the open parts** (the Apache license allows it); the code the open parts ship never
  depends on core code. Some SDK tests read core files to check that both sides agree; they ship nothing.
- **The planned client package** (`@znova/client`): the surface modules import from it will be Apache-2.0
  too, so a module never needs a commercial license to be written or sold.

## Using znova

- **Evaluation** (non-production use with test data, learning it, developing and testing modules) is allowed
  under the root `LICENSE`, with no time limit. Like any free license it can be withdrawn by notice
  (`LICENSE` section 8).
- **Production use, redistribution and commercial deployment** need a written agreement: a **znova Cloud**
  subscription (znova runs it for you) or a **self-hosted commercial license** (you run it on your own
  systems). Every production use needs one, whatever its size; there is no free production tier.
- **Your data is yours**, and so are the modules you write yourself with the SDK. The license claims no
  rights in either.

## Third-party material

Nothing owned by someone else is relicensed. Each dependency keeps its own license, recorded in
`DEPENDENCIES.md` and checked by `cargo deny` against the allowlist in `deny.toml` (decisions 10). The
reference data in `modules/base` comes from Unicode CLDR under the Unicode License v3; its notice is
`modules/base/NOTICE` and must stay with every copy.

## Earlier versions

Until this change the whole repository was under the PolyForm Strict License 1.0.0. Copies obtained
before the change keep those terms for those copies; the licenses above apply from this change on.

## Trademarks

The name "znova" and its logos belong to the copyright holder. No license here, the Apache License 2.0
included (its section 6), grants a right to use them, except to say truthfully where the software comes
from.

## Copyright holder and governing law

The copyright holder is Ayush Patel. The commercial license is governed by the laws of India.

## Contributions

Pull requests are not accepted yet. Before they are, contributors will be asked to sign a contributor
agreement, so the core can stay commercial and the open parts open.

## Enforcement

The software has no license key or other enforcement code. Its terms are enforced by the license itself.
