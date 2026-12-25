# Dependencies

Every direct dependency, with why it is worth its risk. CI will diff this table against the manifests.
Verdicts: adopt, adopt-wrapped (only through the named `zn-*` crate), exception (dated, with expiry).

| Name | Ecosystem | Purpose | Verdict | Wrapper | Licence | Reviewed |
|---|---|---|---|---|---|---|
| serde | crates.io 1.0.230 | (de)serialization derive for manifests and API types; 1.0.230 taken past the cooldown in RO8 (2026-12-25; 1.0.229 was yanked) | adopt | none (derive only) | MIT OR Apache-2.0 | 2026-12-25 |
| serde_json | crates.io | JSON for manifests, filters and API | adopt | none | MIT OR Apache-2.0 | 2026-11-19 |
| tokio | crates.io | async runtime: the database handle, the HTTP server and async tests | adopt | none | MIT | 2026-11-21 |
| tokio-postgres | crates.io | Postgres client with pipelining; a ready fork is kept (one main maintainer) | adopt-wrapped | zn-sql | MIT OR Apache-2.0 | 2026-11-20 |
| argon2 | crates.io | Argon2id password hashing (RustCrypto); no default features, salts from getrandom | adopt-wrapped | zn-auth | MIT OR Apache-2.0 | 2026-11-21 |
| sha2 | crates.io | SHA-256 of session tokens (only the hash is stored), of logic bundles and installed manifests, and of the breached password list's header and body (decisions 7.9) | adopt-wrapped | zn-auth, zn-install | MIT OR Apache-2.0 | 2026-11-21 |
| base64 | crates.io 0.23.1 | base64url encoding of session tokens; 0.23.1 since RO8 (2026-12-25), the version postgres-protocol 0.6.13 takes, so the tree holds one | adopt-wrapped | zn-auth | MIT OR Apache-2.0 | 2026-12-25 |
| getrandom | crates.io | operating-system randomness for tokens and salts | adopt-wrapped | zn-auth | MIT OR Apache-2.0 | 2026-11-21 |
| axum | crates.io 0.8.9 | HTTP routing and middleware (hyper underneath; since SEC-3, 2026-12-16, zn-server serves through its own accept loop on hyper, not `axum::serve`), default features off; `zn-server` enables `http1`, `matched-path` (the route of a request in its log span) and `tokio`; axum types appear only in `zn-server` and `zn_auth::http` | adopt-wrapped | zn-server, zn-auth | MIT | 2026-11-21 |
| tower | crates.io | `ServiceExt::oneshot` to drive routers: `zn_server::local` (the in-process caller for tools) and tests (dev only in zn-auth) | adopt | zn-server | MIT | 2026-11-21 |
| http-body | crates.io | the body trait, to stream a chunked request in zn-auth's tests (dev only; already in the tree through axum) | adopt | none (dev) | MIT | 2026-11-21 |
| rquickjs | crates.io 0.15.0 | QuickJS-ng engine for module logic (tier 1, native); exact pin, features `std` + `array-buffer` only; `allocator`/`rust-alloc` banned (they disable the memory limit; 0.15.0 adds no feature that swaps the allocator or opens host access). 0.15.0 (adopted 2026-12-22, published 2026-11-27) for RUSTSEC-2026-0709: 0.14.0 vendored a QuickJS-ng snapshot without six memory-safety fixes (use-after-frees in `Map`/`Set` `clear` and `FinalizationRegistry.unregister`, a sandbox escape). QuickJS-ng bugs reach RustSec only through `rquickjs-sys`: also watch github.com/quickjs-ng/quickjs security advisories and releases, a fix is a same-day bump | adopt-wrapped | zn-runtime | MIT | 2026-12-22 |
| tracing | crates.io 0.1.45 | structured logs and spans from the server, from zn-sql (a lane's statement and lock timeouts, a server without the client check), and from zn-auth (a breached password list file verified or refused, a failed lookup at sign-in) | adopt | none | MIT | 2026-11-21 |
| tracing-subscriber | crates.io 0.3.24 | writes those logs to stderr with a level from `ZN_LOG`; features `fmt`, `std` only; configured only in `zn_server::logging` (also for `zn`) | adopt | zn-server | MIT | 2026-12-25 |
| typescript | npm 7.1.2 | type checking of the SDK, spec examples and modules (`tsc --noEmit`), and its scanner (`typescript/ast`) in `zn-build`, which finds `import()` in logic files by token (`packages/sdk/src/scan.ts`; a dependency of `@znova/sdk`, read-only in the build sandbox); build time only, never shipped into a bundle or the server: Node strips types at run time. The scanner is TypeScript's `ast` entry point, pinned with the compiler; `test/scan.test.ts` catches a change on upgrade. Published 2026-12-17; 7.1 dropped the `unstable/` prefix of its entry points and replaced the virtual file system of `typescript/fs` with request file systems; the shadow parser (`shadow-parse.ts`) uses `typescript/ast`, `typescript/async` (the compiler's API) and `typescript/fs`, and hands the compiler a full request file system and a host file system that serve only the module sources (`shadow-host.ts`, `test/shadow-host.test.ts`) | adopt-wrapped | @znova/sdk (`scan.ts`; `tsc` itself is a dev tool) | Apache-2.0 | 2026-12-25 |
| @typescript/typescript-<os>-<arch> | npm 7.1.2 | the native `tsc` binary for each platform, pulled by typescript as optional dependencies (only the matching one installs); moves with typescript | adopt | none (dev tool) | Apache-2.0 | 2026-12-25 |
| hyper | crates.io 1.13.1 | HTTP/1.1 client connection for outbound requests (`client::conn::http1`: no pool, no connector, no DNS, no proxy); features `client`, `http1` (`server` in tests only); already in the tree through axum. zn-server (2026-12-16, SEC-3): the HTTP/1 server connection of both listeners (`server::conn::http1` with its header read timeout and a timer of our own, decisions 8 "Listener limits"), features `http1`, `server`, both already enabled in the tree; its client side stays refused outside zn-egress (`tools/check_repo.py`, rule 12). On any hyper bump, re-check how `proto/h1/conn.rs` uses the timer (our `Clock` assumes it times only request heads, armed at a connection's start and after each answer); the live test `an_idle_connection_is_closed_and_a_next_head_has_the_header_timeout` (zn-server `tests/listener.rs`) is the canary. Re-checked for 1.13.1 (RO8, 2026-12-25): a parsed head no longer drops the header read future, so each later head calls `Timer::reset` on the kept one instead of `sleep_until`; our `Clock::reset` re-arms the same `HeadWait` (`HeadWait::arm`, which `new` also runs), so the timing is unchanged | adopt-wrapped | zn-egress, zn-server (axum and hyper-util upstream) | MIT | 2026-12-25 |
| hyper-util | crates.io 0.1.22 | `rt::TokioIo`, the adapter between tokio sockets and hyper's IO traits (feature `tokio` only; the legacy client with its pool and connector is not used); already in the tree through axum. zn-server uses the same adapter for its listeners' sockets (2026-12-16, SEC-3) | adopt-wrapped | zn-egress, zn-server (axum upstream) | MIT | 2026-11-24 |
| rustls | crates.io 0.23.49 | the only TLS stack; features `aws_lc_rs` (the provider: aws-lc-rs 1.20.0 / aws-lc-sys 0.48.0, ISC AND Apache-2.0 OR ISC, sys adds MIT and BSD-3-Clause; built with the `cc` builder, no cmake run), `prefer-post-quantum`, `std`, `tls12`; no `logging` | adopt-wrapped | zn-egress, zn-sql (Postgres TLS) | Apache-2.0 OR ISC OR MIT | 2026-11-24 |
| tokio-rustls | crates.io 0.26.6 | the TLS handshake over a tokio socket; default features off (rustls' features apply) | adopt-wrapped | zn-egress, zn-sql (Postgres TLS) | MIT OR Apache-2.0 | 2026-11-24 |
| rustls-platform-verifier | crates.io 0.7.1 | certificate verification against the system's root certificates (on Linux: rustls-native-certs plus WebPKI); default features off. The image needs the system CA bundle | adopt-wrapped | zn-egress, zn-sql (Postgres TLS) | MIT OR Apache-2.0 | 2026-11-24 |
| aws-lc-rs | crates.io 1.20.0 | stored secrets (decisions 7.6): AES-256-GCM-SIV through `RandomizedNonceKey` and random key bytes from `aws_lc_rs::rand`; in zn-auth (decisions 7.9) SHA-1 through `digest::SHA1_FOR_LEGACY_USE_ONLY`, only to match the breached password corpus's format, never for security, and the repository's one constant-time compare `zn_auth::token::ct_eq` over `constant_time::verify_slices_are_equal`; already built as rustls' provider (same version, ISC AND Apache-2.0 OR ISC, aws-lc-sys adds MIT and BSD-3-Clause); default features off, only `aws-lc-sys`. zn-files (2026-12-23, decisions 7.8): SHA-256 of each upload as it is written (`aws_lc_rs::digest`) and random spool file names (`aws_lc_rs::rand`), the same build | adopt-wrapped | zn-secret, zn-auth, zn-files (and rustls, rustls-webpki, rcgen upstream) | ISC AND (Apache-2.0 OR ISC) | 2026-12-25 |
| unicode-normalization | crates.io 0.1.26 | NFC of uploaded file names before their rules and length are checked (decisions 7.8 "File names"); default features off, `std` only; already in the tree through stringprep (tokio-postgres' SCRAM) at the same version, adding nothing to the build | adopt-wrapped | zn-files (and stringprep upstream) | (MIT OR Apache-2.0) AND Unicode-3.0 | 2026-12-23 |
| rcgen | crates.io 0.14.12 | test CAs and server certificates generated at test time, for zn-egress's local TLS server and zn-sql's TLS proxy in front of the dev Postgres, so no private key is ever committed (dev only); features `aws_lc_rs` only | adopt | zn-egress, zn-sql (dev) | MIT OR Apache-2.0 | 2026-11-24 |
| futures-core | crates.io 0.3.34 | the `Stream` trait only, to read a tokio-postgres `RowStream` row by row so each read is cut to its byte budget while it arrives (zn-sql `db/read.rs`); default features off; already in the tree through tokio-postgres | adopt | none (zn-sql only) | MIT OR Apache-2.0 | 2026-12-12 |
| @vue/compiler-dom | npm 3.6.0-rc.20 | Vue's template parser, to read each `views/<name>.vue` exactly as Vue will compile it (decisions 4.2 part 11.1): `parse(text, {parseMode: "sfc", comments: false, prefixIdentifiers: false})` in zn-build's parent process only, never in the sandbox, loaded on the first view; build time only, never shipped. Exact pin under decisions 10's dated exception while Vue 3.6 is a release candidate: rc.20 (published 2026-12-18), the newest outside the 7-day cooldown when added (rc.21 was published 2026-12-25); bump with the client's Vue and drop the exception at 3.6.0. Its resolved closure is ten packages (the rows below), counted against the dependency budget; each package's manifest and real path is in zn-build's tool hash, so any bump rebuilds every module | exception (until Vue 3.6.0 is released) | @znova/sdk (`view-parse.ts`, the only importer; `tools/check_repo.py` refuses `@vue/` and `vue` imports elsewhere) | MIT | 2026-12-26 |
| @vue/compiler-core | npm 3.6.0-rc.20 | the parser and node types under `@vue/compiler-dom`; moves with it | adopt | none (transitive of @vue/compiler-dom) | MIT | 2026-12-26 |
| @vue/shared | npm 3.6.0-rc.20 | helpers shared by the Vue compiler packages; moves with them | adopt | none (transitive of @vue/compiler-dom) | MIT | 2026-12-26 |
| entities | npm 7.0.1 | decodes HTML entities in a view's text and attribute values (as Vue's parser does); a dependency of `@vue/compiler-core`; published 2026-01-21 | adopt | none (transitive of @vue/compiler-dom) | BSD-2-Clause | 2026-12-26 |
| @babel/parser | npm 7.29.20 | the expression parser of `@vue/compiler-core`; never called, since `prefixIdentifiers: false` keeps every expression as text, but loaded with it; published 2026-12-15 (7.29.21 was inside the cooldown) | adopt | none (transitive of @vue/compiler-dom) | MIT | 2026-12-26 |
| @babel/types | npm 7.29.20 | node types of `@babel/parser`; moves with it | adopt | none (transitive of @vue/compiler-dom) | MIT | 2026-12-26 |
| @babel/helper-string-parser | npm 7.29.20 | a dependency of `@babel/types`; moves with it | adopt | none (transitive of @vue/compiler-dom) | MIT | 2026-12-26 |
| @babel/helper-validator-identifier | npm 7.29.20 | a dependency of `@babel/types`; moves with it | adopt | none (transitive of @vue/compiler-dom) | MIT | 2026-12-26 |
| estree-walker | npm 2.0.2 | a tree walker of `@vue/compiler-core`; published 2020-12-08, the 2.x line it asks for | adopt | none (transitive of @vue/compiler-dom) | MIT | 2026-12-26 |
| source-map-js | npm 1.3.0 | source maps of `@vue/compiler-core`'s code generation, unused by a parse; published 2026-11-29 | adopt | none (transitive of @vue/compiler-dom) | BSD-3-Clause | 2026-12-26 |

## Tools and CI

| Name | Ecosystem | Purpose | Verdict | Wrapper | Licence | Reviewed |
|---|---|---|---|---|---|---|
| cargo-deny | release binary 0.20.2 | licence, ban, source and advisory checks, and the build-script allowlist (`deny.toml` `[bans.build] allow-build-scripts`: a crate that gains a build script fails until it is reviewed and listed with its reason) (pinned by checksum in CI; install locally only to run it yourself) | adopt | none | MIT OR Apache-2.0 | 2026-11-20 |
| oxlint | npm 1.98.0 | TypeScript lint (`pnpm lint`, config `.oxlintrc.json`; decisions 9): a native binary pulled as `@oxlint/binding-<os>-<arch>` optional packages, no install script; published 2026-12-14 | adopt | none (dev tool) | MIT | 2026-12-24 |
| oxlint-tsgolint | npm 7.1.2000 | the type-aware helper of `oxlint` for the promise rules; a native binary (`@oxlint-tsgolint/<os>-<arch>`), no install script; its 7.1 line matches `typescript` 7.1, so bump the two together; published 2026-12-17, the first 7.1 release (7.0.2009 was the last 7.0 one) | adopt | none (dev tool) | MIT | 2026-12-25 |
| actions/checkout | GitHub Actions | CI checkout, pinned by commit SHA (v7.0.1, released 2026-07-20; the latest release on 2026-12-24) | adopt | none | MIT | 2026-12-24 |
| pnpm audit exceptions | pnpm 12.30.1 `audit.ignore` | none today. The daily scan fails on any advisory; one that does not apply is listed by GHSA id under `audit.ignore` in `pnpm-workspace.yaml` with a comment giving the reason, and gets its own row here; `pnpm audit` clean in RO8 (2026-12-24) | rule | none | n/a | 2026-12-24 |
| actions/cache | GitHub Actions | CI cargo and pnpm caches: `restore` on every run, `save` on pushes to main only, pinned by commit SHA (v6.1.0, released 2026-06-26; the latest release on 2026-12-24) | adopt | none | MIT | 2026-12-24 |
| actions/setup-node | GitHub Actions | CI Node from .nvmrc, pinned by commit SHA (v7.2.0, released 2026-12-02: avoids API rate limits on the Node manifest, excludes prereleases from aliases; the latest release on 2026-12-24) | adopt | none | MIT | 2026-12-24 |
| pnpm | npm 12.30.1 | package manager, pinned by `packageManager` with its sha512; runs the supply-chain settings in `pnpm-workspace.yaml` (7-day cooldown, no scripts). CI installs it with `npm ci` of `tools/pnpm`, whose lockfile pins the wrapper (the same sha512) and the `@pnpm/exe.<platform>` binary it runs (CI-7) | adopt | none | MIT | 2026-12-24 |
| valgrind | Ubuntu package (the pinned `ubuntu-24.04` runner image) | the CI `perf` job: cachegrind (instructions) and DHAT (heap blocks) per bench iteration, run by `tools/bench.py` against `tools/bench-baselines.json`; never linked, shipped or needed locally | adopt | none (CI tool) | GPL-2.0-or-later | 2026-12-13 |
| actions/upload-artifact | GitHub Actions | the `rust` job hands its stripped `zn` to the upgrade test (RO2) as an artifact of the same run (one day), pinned by commit SHA (v7.0.2, released 2026-10-07; the latest release on 2026-12-24) | adopt | none | MIT | 2026-12-24 |
| actions/download-artifact | GitHub Actions | the upgrade test (RO2) takes that `zn` from the same run, so no token and no `actions: read`; pinned by commit SHA (v8.0.2, released 2026-10-07; the latest release on 2026-12-24) | adopt | none | MIT | 2026-12-24 |

## Data sources

Reference data shipped in module records, not code. Each source, what was taken, and its licence.

- **Unicode CLDR** (cldr-json 49.0.0, released 2026-10-22, Unicode License v3, SPDX `Unicode-3.0`,
  permissive), archive `cldr-49.0.0-json-full.zip`, sha256
  `3b1f5d684d29c541d3acf91fe834b3fe36ae0f34775e3ee50e93558bf14ca174`. `tools/base_data.py` downloads it
  from `github.com/unicode-org/cldr-json` into a temporary directory, verifies that hash and reads three
  files from it (the archive itself is never shipped or depended on): the English currency display names, the English
  territory names, and the current legal-tender and minor-unit data (the latter only cross-checks the ISO
  4217 digits kept by hand). The ISO 4217 / ISO 3166-1 alpha-2 codes stay the record keys. The licence
  requires its notice to accompany copies of the data: `modules/base/NOTICE` carries it.
- **Written by hand in `tools/base_data.py`** (our own): ISO 4217 minor units, the selection rule (legal
  tender only: no fund codes BOV CHE CHW CLF COU MXV USN UYI UYW, no metal, testing or other X* units
  except XAF XCD XCG XOF XPF; withdrawn codes drop out through CLDR's tender dates, SVC and VED are kept
  so record keys stay stable), the country-to-currency mapping (BG and HR on EUR), nine readable country names (CLDR's formal-style names such as "St. Lucia" and "Congo - Brazzaville" are kept otherwise), the
  currency symbols, the language endonyms, and units with their exact SI and international factors.

## Cooldown bypasses

Each time a version younger than the 7-day cooldown was taken, with the owner's approval and a
`Security-Bypass:` line in the commit.

- **pin-project-lite 0.2.17 -> 0.2.19** (2026-12-05, transitive: axum, tokio, futures-util, tokio-postgres).
  0.2.19 (published 2026-12-02) fixes an unsoundness (`project_replace` and `PinnedDrop` accepted together,
  which can break the drop guarantee: taiki-e/pin-project-lite#100); every earlier version was yanked, so
  cargo-deny refused the old lock entry. Only this crate changed in `Cargo.lock`.
- **serde_json 1.0.154 -> 1.0.157** (2026-12-08, direct). 1.0.157 (published 2026-12-07) fixes RUSTSEC-2026-0649
  (deserializing a `RawValue` from a map skipped JSON validation) and RUSTSEC-2026-0650 (parsing a `Value` from
  untrusted input could overflow the stack); the server parses request bodies with it. Only this crate changed in
  `Cargo.lock`.
