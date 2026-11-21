# Dependencies

Every direct dependency, with why it is worth its risk. CI will diff this table against the manifests.
Verdicts: adopt, adopt-wrapped (only through the named `zn-*` crate), exception (dated, with expiry).

| Name | Ecosystem | Purpose | Verdict | Wrapper | Licence | Reviewed |
|---|---|---|---|---|---|---|
| serde | crates.io | (de)serialization derive for manifests and API types | adopt | none (derive only) | MIT OR Apache-2.0 | 2026-11-19 |
| serde_json | crates.io | JSON for manifests, filters and API | adopt | none | MIT OR Apache-2.0 | 2026-11-19 |
| tokio | crates.io | async runtime: the database handle, the HTTP server and async tests | adopt | none | MIT | 2026-11-21 |
| tokio-postgres | crates.io | Postgres client with pipelining; a ready fork is kept (one main maintainer) | adopt-wrapped | zn-sql | MIT OR Apache-2.0 | 2026-11-20 |
| rquickjs | crates.io | QuickJS-ng engine for module logic (tier 1, native); exact pin, features `std` + `array-buffer` only; `allocator`/`rust-alloc` banned (they disable the memory limit). QuickJS-ng CVEs are not in RustSec: watch github.com/quickjs-ng/quickjs security advisories and releases, a fix is a same-day bump | adopt-wrapped | zn-runtime | MIT | 2026-11-21 |
| typescript | npm 7.0.2 | type checking of the SDK, spec examples and modules (`tsc --noEmit`); dev only, never shipped: Node strips types at run time | adopt | none (dev tool) | Apache-2.0 | 2026-11-20 |
| @typescript/typescript-<os>-<arch> | npm 7.0.2 | the native `tsc` binary for each platform, pulled by typescript as optional dependencies (only the matching one installs) | adopt | none (dev tool) | Apache-2.0 | 2026-11-20 |

## Tools and CI

| Name | Ecosystem | Purpose | Verdict | Wrapper | Licence | Reviewed |
|---|---|---|---|---|---|---|
| cargo-deny | release binary 0.20.2 | licence, ban, source and advisory checks (local `~/.local/bin`, CI checksum-pinned) | adopt | none | MIT OR Apache-2.0 | 2026-11-20 |
| actions/checkout | GitHub Actions | CI checkout, pinned by commit SHA | adopt | none | MIT | 2026-11-20 |
| actions/setup-node | GitHub Actions | CI Node from .nvmrc, pinned by commit SHA (v7.1.0) | adopt | none | MIT | 2026-11-20 |
| pnpm | npm 12.20.0 | package manager, pinned by `packageManager` with its sha512; runs the supply-chain settings in `pnpm-workspace.yaml` (7-day cooldown, no scripts) | adopt | none | MIT | 2026-11-20 |
