# Dependencies

Every direct dependency, with why it is worth its risk. CI will diff this table against the manifests.
Verdicts: adopt, adopt-wrapped (only through the named `zn-*` crate), exception (dated, with expiry).

| Name | Ecosystem | Purpose | Verdict | Wrapper | Licence | Reviewed |
|---|---|---|---|---|---|---|
| serde | crates.io | (de)serialization derive for manifests and API types | adopt | none (derive only) | MIT OR Apache-2.0 | 2026-11-19 |
| serde_json | crates.io | JSON for manifests, filters and API | adopt | none | MIT OR Apache-2.0 | 2026-11-19 |
| tokio | crates.io | async runtime and synchronisation for the database handle | adopt-wrapped | zn-sql | MIT | 2026-11-20 |
| tokio-postgres | crates.io | Postgres client with pipelining; a ready fork is kept (one main maintainer) | adopt-wrapped | zn-sql | MIT OR Apache-2.0 | 2026-11-20 |

## Tools and CI

| Name | Ecosystem | Purpose | Verdict | Wrapper | Licence | Reviewed |
|---|---|---|---|---|---|---|
| cargo-deny | release binary 0.20.2 | licence, ban, source and advisory checks (local `~/.local/bin`, CI checksum-pinned) | adopt | none | MIT OR Apache-2.0 | 2026-11-20 |
| actions/checkout | GitHub Actions | CI checkout, pinned by commit SHA | adopt | none | MIT | 2026-11-20 |
| actions/setup-node | GitHub Actions | CI Node from .nvmrc, pinned by commit SHA (v7.1.0) | adopt | none | MIT | 2026-11-20 |
