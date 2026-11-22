# Status

The living plan: where the work is, what comes next, and what the owner decided. Read it at the start of
every session and after every context compaction; update it in the same commit as the work it describes.
`decisions.md` says what was chosen, `structure.md` says where things go, this file says where we are.

## Owner preferences (standing)

- **No compromise on code.** Strict types, every lint clean, tests for all logic, root-cause fixes only.
  Never weaken a check to get green.
- **Speed is a feature** everywhere: request path, database access, UI and build.
- **Plan is approved.** The owner approved the whole plan (decisions + structure + phases) on 2026-11-20
  and does not review each step; ask only when a decision is genuinely theirs.
- **Design goes flow by flow.** Before each UI flow the owner brings design inspiration (apps, look and
  feel); nothing visual is designed ahead of that.
- **Own design and motion.** Components, layout, tokens and animation are our own code, kept as light and
  fast as possible. Icons and other assets may come from outside sources.
- **Parallel agents are welcome** for independent work; keep batches small enough to finish inside one
  usage window, commit WIP often.
- No ticket IDs for this project.

## Backend milestone (owner, 2026-11-20)

The whole backend is finished before any frontend work: someone given the framework can write a complete
module and it works. Core and platform:

- **Core:** every field kind and relation; create, read, write, delete, search, count, group; stored
  computes, defaults, constraints, actions; access and record rules on every channel; module install,
  upgrade and migrations; HTTP API with login and sessions; multi-tenancy; the `zn` CLI; module `base`.
- **Platform:** jobs and schedules, files, mail out and in, PDF reports, sequences, money and i18n,
  audit and history, webhooks, AI runtime and MCP.

**Held for the frontend.** Functions whose purpose is live behaviour in the UI are built only after the
frontend exists, and are listed here before the backend is declared done:

- onchange handlers (form values recomputed while the user edits);
- live (non-stored) computes previewed in the form before save;
- client-side evaluation of view conditions (visible, readonly, required);
- realtime subscriptions from the browser (the server side of the change feed is backend work).

## Phase

**Phase 0 batch A: done 2026-11-21.** Every piece is on `main`, reviewed and green in CI.

| Piece | State |
|---|---|
| Repo foundation, gates, CI (Rust, TS, cargo-deny), agents, skills, `zn_app` role | done |
| Contracts: manifest, filter AST, physical names (incl. PK and sequence), catalog keys | done |
| `zn-sql` renderer, params, decode, `Db`/`Tx`, `admin` feature + `zn-testkit` | merged (62cf9d8) |
| `zn-engine` registry, `zn check`, filter/access/order compiler | merged (7a7150a) |
| `@znova/sdk`, `spec/`, contract test | merged (#1, 436dc26) |
| `zn-sql::ddl` + `zn-schema` planner, grants, `AppRole` | merged (#2, b256568) |
| `znova.in` coming-soon page (`deploy/landing/`), VM cleaned of old deploys | done |
| Batch B: `zn-runtime` | merged (#3); follow-ups merged (#7, 3ce5e9d); json_cost charges 3x the text for the parser scratch buffer (#9). Follow-up: ban serde_json `preserve_order`, `arbitrary_precision` and `float_roundtrip` in deny.toml (they change what json_cost bounds) |
| Batch B: `zn-auth` | merged (#4): passwords, sessions, lockout per client network plus backstop, limiter, axum routes, `protect`, Fetch Metadata guard, tests as `zn_app`; the 3 security must-fixes re-checked before merge. Follow-ups: the `failure_floor` does not cover `ZN-A505` (a locked account never hashes, so under a saturated hash pool an unknown login can answer A505 where a locked one answers A501); a DB error ending the previous cookie session after a successful sign-in leaves the new session row unused until it expires |
| Batch B: `zn-server` (`zn-sql` `DeleteLinks`, `DdlOp::CreateControlTable`, `ddl::FrameworkMigration`, `zn_sql::control` with `migrator`; config, migration runner, tenant layer, record API, hardening, health, shutdown) | PR #6 (squashed `feat/zn-server`; #5 closed for a secret-shaped literal): review fixes done (`ref_many` updates keep links the caller cannot see, unreadable `ref` targets read as null also as group keys, host cache split by hits and misses with shared lookups, control role connection `ZN_CONTROL_DATABASE_URL` and the `ZN-H434` startup gate, lock before `lock_timeout`, resumable op-by-op entries, JSON NUL walk); main merged and zn-auth wired (`with_auth`: `protect` on the record API, sign-in routes under `/api/v1/auth`, `ClientIp` from the socket, auth framework migrations in the runner, a real sign-in test); the binary uses `NoUsers` as its principal source until module `base`; second review: startup refuses a pool role RLS would not filter (`ZN-H435`), control-table check covers switchable roles, readiness is two pings with a background session probe (`startup.rs`), migrations retry busy tables (`55P03`) without a statement timeout, every resume step tested (`zn-sql/tests/migrator.rs`), migration ids `<owner>-NNNN-<name>` |
| Batch C started: module logic contract (decisions 2.1, 2.2, 7.1) | merged (#12, reviewed twice): manifest `logic`, `principal`, `default_function`, model `actions`, constraint kind `logic`; `zn_engine::encoding`; registry and `zn check` codes `ZN-E176`-`ZN-E183`; SDK `bundle.ts` (logic bundle built in the sandbox), `logic.ts` (`action`, `logic`, principal), `logic-types.ts`, build codes `ZN-M038`-`ZN-M040`; examples: base declares the principal, sales has logic |

## Next, in order (resume here)

1. Finish batch B from the handoffs (resume the same agents, or new `rust-builder` agents on the pushed branches). Decided mid-batch: control tables use a new typed `DdlOp::CreateControlTable` (no RLS, no app grant); zn-server owns the single framework-migration runner (`zn_migration` table, advisory lock) and applies `zn_auth::framework_migrations()`. Scope: `zn-server` (HTTP API: generic search/read/create/update/
   delete/group/action endpoints through the engine's `scope` path, login and sessions, tenant routing,
   security headers), the `zn` CLI (`new`, `build` wrapping zn-build, `check --json`, `plan`, `migrate`,
   `serve`, `test`), and the QuickJS logic bridge `zn-runtime` (decisions 2.1; built on `feat/zn-runtime`: engine trait, columnar batch, QuickJS-ng adapter, pool, conformance suite, benchmark, deny feature ban; in review as PR #3).
2. Server follow-ups from the PR #6 review: the uncapped count still reads `count(*)` over a
   `LIMIT 10001` page of ids (one `count(*)` over a limited subquery is cheaper); deep `offset` paging
   needs a cap or keyset paging; hyper header-read timeouts and connection limits are set at
   deployment (proxy) until the server sets them; `rich_text` sanitising and `email`/`url` validation
   on write; cap the links loaded per `ref_many` field per page (or a row budget, signalled in the
   response), since `records/links.rs` reads every link of up to 10,000 sources; once `base:user`
   exists, treat `created_by`/`updated_by` as refs in `records/fields.rs` `Selection` so reads hide
   users the caller cannot read.
   Small follow-ups: the killable worker process as the logic engine's last-resort limit (decisions 2.1)
   and isolated JS workers with no network, credentials or secrets (decisions 10); enforce the build-script allowlist (decisions 10; rquickjs-sys runs `cc`), `physical::Catalog` iterator (retired-name reuse), a producer for `Plan.warnings`,
   bundle `spec/manifest.schema.json` with the SDK; zn-auth follow-ups: a sweep job for expired and
   revoked `zn_session` rows and stale `zn_login_failure` rows (with zn-jobs), breached-password checks
   on new passwords (needs zn-egress), the sign-in limiter to Valkey when the server scales out, NFC
   normalisation of logins and zeroizing password buffers (each needs a dependency: argon2's `zeroize`
   feature, a Unicode normalisation crate).
3. Batch C: module `base` (users, roles, companies, currencies, countries, languages, units, user
   preferences for dock, widgets and layouts), install/upgrade end to end with the migration executor.
   The module logic contract landed first (decisions 2.1 "Values in logic", 2.2, 7.1 principal). Next,
   in parallel, each against that contract: (a) the `zn` CLI; (b) the install/upgrade executor (checks
   `logic.sha256` and the compiled exports, keeps role records in step with installed roles); (c) logic
   wiring in the server write path (function defaults, stored computes, logic constraints, the action
   endpoint, the `PrincipalSource` reader and the credential sync, plus the small `zn-runtime` changes
   listed in decisions 2.1); (d) module `base` (declares the principal). Open: how a write set refers
   to a record an earlier op of the same set creates (orders with lines); action arguments (a declared
   `params` shape); an SDK decimal helper library inlined into bundles; first-user bootstrap per tenant.
4. Batch D: platform (jobs, files, mail, PDF, sequences, money/i18n, audit/history, webhooks, search
   providers for the launcher, AI + MCP).
5. Design prototype (in progress, alongside backend work): rebuild the home per docs/design.md "Home screen v2" once the owner's AI wallpaper is in `design/desktop/assets/wallpapers/`; the design agent's branch has the file split and the first fixes (handoff in notes/handoff/design-proto.md).
6. Frontend phase after the backend milestone: design in Open Design from `docs/design.md`, then the
   client, then `zn ui`; then the held UI-realtime functions.

## Engine contract changes during batch B

- Caller conditions on a `ref` treat an unreadable target as empty; sorting on a `ref` needs every
  target readable, default orders may not name one (`ZN-E175`). Recorded in decisions 7.
  Grouping on a `ref` lives in the server (`records/group.rs`): it calls `sees_every_target_of` for
  every `ref` group key and counted field and refuses hidden targets (`ZN-H421`); an engine
  aggregate compile, when it comes, must do the same. Follow-up: once `zn-sql` `Aggregate` can group
  by an expression, put hidden targets into one null group instead of refusing. Record reads return
  null for a hidden `ref` in the HTTP API (`links::hide`); every other channel must too. `created_by`/`updated_by` are user ids compared
  and sorted without a guard: guard them like refs once module `base` gives users read rules.

## Decisions made during batch A reviews (recorded or to record on merge)

- Access is monotonic: adding a role never removes rows (engine branch records it in decisions.md).
- Filters are two-valued: `not`, `!=`, `not_in` keep empty values; In [] is false, NOT IN [] is true.
- Reserved SQL words are allowed as field names (identifiers are always quoted).
- `pii` is required on string-like, json, file, date and datetime fields.
- Primary keys and identity sequences get names from `physical::object_name`; `__` is banned in entity and
  field names.
- Own vocabulary: people and organisations are `contacts:contact`.

## Findings that shape the next code

- The RLS tenant setting cannot share an implicit transaction with the statement through the Postgres
  client's public API: every call sends its own Sync. Reads use a single statement that sets the tenant
  in a subquery; writes use a short explicit transaction (they need one for the outbox row anyway).
  Proved as `zn_app` in `crates/zn-sql/tests/rls.rs` (also 400 pipelined reads for two tenants on one
  connection) and `tests/plans.rs` (thousands of rows, planner settings toggled, plan shape checked).
- Measured 2026-11-21 on the dev laptop under load (`cargo run -p zn-sql --release --example measure`):
  bare round trip 94-130 us; scoped read (one statement) 340-590 us sequential, 125-175 us/op at 32
  concurrent tasks; the same read as BEGIN/SELECT/COMMIT 465-740 us and 140-230 us/op; a write
  transaction with one insert 1.3-2.1 ms sequential (commit flush), 0.45-0.65 ms/op concurrent. Server
  time of the read is about 0.11 ms warm (0.075 ms planning), so a per-connection statement cache and
  a client-side profile are the next speed levers. Cloning a 20k-row test database: WAL_LOG 76-246 ms,
  FILE_COPY 87-387 ms; the testkit uses WAL_LOG.
- `set_config` is parallel-unsafe, so scoped reads never get a parallel plan; large reports may want
  the transaction path instead.
- Tests in other crates use `zn_testkit::TestDb` inside one `zn_sql::block_on` around the test body,
  so they need no tokio dependency.
- The development database role is a superuser, which bypasses RLS: isolation tests must run as a
  non-superuser role.
- Cargo honours the 7-day cooldown only on the pinned toolchain; build inside the repo.
- The engine backslash-escapes `%`, `_` and `\` in `contains`/`icontains`/`starts_with` patterns, and the
  `zn-sql` renderer emits `ESCAPE '\'` on every `LIKE`. `not_in` always compiles to `NOT IN ... OR IS NULL`
  (two-valued, and safe while a column is being made required).
- `physical::Catalog` has no iterator, so the planner cannot see tables of models, or columns of fields,
  retired in earlier releases; reusing such a name is caught only by Postgres at apply time.

## Tooling (this machine)

- Node: the repo pins 26.13.1 in `.nvmrc` (`nvm use`); the machine default stays 26.8.2 because global CLIs live there.
- `.claude/settings.json` (committed) re-injects this file at session start and after every compaction,
  and regenerates `docs/generated/code-map.md` (`tools/code_map.py`): a per-file overview for agents.
- Code navigation: the typescript-lsp and rust-analyzer-lsp plugins (local settings; rust-analyzer from the
  pinned toolchain) give go-to-definition and find-references.
- CI's heavy Rust job runs on the self-hosted VM runner `znova-vm` (repo variable `ZN_RUNNER`, set
  2026-11-22; the runner's `.path` includes `~/.cargo/bin`).
- Personal `.claude/settings.local.json` turns off unrelated plugins and skills (SEO, video, marketing
  design, the minimal-code mode, other-domain skills), and enables typescript-lsp, rust-analyzer-lsp, security-guidance and
  context7 for this project only.
- TypeScript 7 has no tsserver: `~/.local/bin/typescript-language-server` is a shim to `tsc --lsp --stdio`.
- security-guidance reviews commits only (`ENABLE_STOP_REVIEW=0` in the local settings); each review
  counts against the usage limit.

## Waiting on the owner

- Nothing blocking. Later: the machine-wide default Node stays 26.8.2 for now (owner, 2026-11-20); the
  owner deletes the old GitLab project themselves.

## Private research

`notes/` (untracked here) is its own private repo, `znova-research`: research reports and agent handoffs.
Commit and push it whenever a report or handoff changes.

## Release checklist (later)

- Turn on branch protection for `main` (required checks, no force push, linear history): GitHub allows it
  on private repositories only with Pro. Until then the Bash hook, deny rules and `merge-branch` skill hold it.
- Choose the project licence (crates are unpublished until then; cargo-deny skips private crates).
- Enable GitHub private vulnerability reporting once the repository is public (unavailable while private).
