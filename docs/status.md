# Status

The living plan: where the work is, what comes next, and what the owner decided. Read it at the start of
every session and after every context compaction; update it in the same commit as the work it describes.
`decisions.md` says what was chosen, `structure.md` says where things go, this file says where we are.

## Autopilot mode (read first, also after every compaction)

The owner is not present while the autopilot runs the lead. The rules (also in CLAUDE.md, "Autopilot mode"):

1. The owner cannot answer. Never ask a question in the chat or with `AskUserQuestion`, never wait for an
   answer and never stop other work for one.
2. Decide yourself with your own recommendation, as long as quality is not compromised, no data is capped
   (rule 18) and speed stays at the top. Record the choice and its reason in `docs/decisions.md` as usual.
3. Only a genuine owner decision (a real preference, money, a risk to the owner, an action outside the
   repository that cannot be undone) goes into the private owner-questions note under a dated "Open" heading,
   with a recommendation. Then continue with the next unblocked item. Everything else you decide.
4. Framework migrations and module version bumps never need the owner (owner, 2026-12-15, drops and contracts
   included). Keep `docs/decisions.md` section 5, the tests and the reviewer's check, and write it in the notes.
5. Use the whole usage window: idle below the soft limit is waste, so take the next unblocked item of the lead's
   queue. The autopilot nudges an idle lead.
6. A permission prompt that was declined was declined by the autopilot, never by the owner (it declines only
   unsafe ones and says so). Never read a rejection as an owner decision: find a safer way, or note it and go on.
7. The bar for every decision taken in the owner's place: no compromise on quality, no cap on data, speed at the
   top. Never trade one of them away to avoid a decision.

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
- **No fixed line limit** (2026-11-22): files are split by feature and kept readable; the guard no
  longer counts lines.
- **The owner's standing job (2026-12-14): the repository is public and it stays tidy and safe.**
  - Every change goes branch, pull request, reviewer agent, green CI, squash merge. Nothing goes straight to `main`.
  - GitHub Actions grow with the code: a job or check lands with every feature (module builds, `zn check` and
    `zn test`, the perf and security gates, each new crate). Actions are pinned by commit SHA and upgraded as far
    as the 7-day cooldown allows. Use caching, path filters and concurrency groups. Every job is fast and green;
    a red or missing check is a bug to fix first.
  - CI is GitHub-hosted only: never self-hosted runners, never `pull_request_target`.
  - Nothing private in the repository: no email but the owner's public one, no IP addresses, tokens, local paths,
    private notes or handoffs.
  - `main` is protected: required checks, linear history, squash merge through a pull request only. Push
    protection is on: a blocked push is fixed (remove the secret), never bypassed.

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

**Phase 0 batch A: done 2026-11-21. Batch B: done 2026-11-22.** Every piece below is on `main`, reviewed and
green in CI. Batch C has merged (private #12, #14, #18 to #24); what is left of it is in Next. Merged since: private #40,
#43 to #48 and #50 (rows below). Pull request numbers: work merged before the repository went public (2026-12-14) has
its number in the earlier private repository (private #1 to #67, each row with its commit hash); public numbers
restarted at #1, so a row that cites a commit hash is the way to tell the two apart.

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
| Batch B: `zn-server` (`zn-sql` `DeleteLinks`, `DdlOp::CreateControlTable`, `ddl::FrameworkMigration`, `zn_sql::control` with `migrator`; config, migration runner, tenant layer, record API, hardening, health, shutdown) | merged (#6, 10c1aaa); review follow-ups in background item 1 |
| Batch C started: module logic contract (decisions 2.1, 2.2, 7.1) | merged (#12, reviewed twice): manifest `logic`, `principal`, `default_function`, model `actions`, constraint kind `logic`; `zn_engine::encoding`; registry and `zn check` codes `ZN-E176`-`ZN-E183`; SDK `bundle.ts` (logic bundle built in the sandbox), `logic.ts` (`action`, `logic`, principal), `logic-types.ts`, build codes `ZN-M038`-`ZN-M040`; examples: base declares the principal, sales has logic |
| Contract: `module.ts` `disabled` (owner-approved debugging switch, decisions 5) | merged (#14, fe46833): SDK skips listed `models/`/`logic/` files, keeps their lockfile entries, `ZN-M041`/`ZN-M042`; manifest `module.disabled`; `zn check` `ZN-E184`-`ZN-E186`; planner keeps disabled models and extension fields with warning `ZN-M011` (first producer of `Plan.warnings`); `Plan::has_disabled`, `Registry::has_disabled` and `zn_schema::installed_after` for the install executor, which refuses a dev build on a non-dev database |
| Contract Step 0: write-set `tmp` labels, action `params`, `@znova/sdk/decimal`, scanner import check | merged (private #18, 9900ee4; branch `contract/write-sets-action-params`, decisions 2.1/2.2): `zn_runtime` `IdRef`, `WriteSet::labels`/`Labels::id`, string ids in write sets; manifest `actions[].params` (registry `Param`, `zn check` `ZN-E187`); SDK `action({ params })`, `Params.args`, `TmpRef`; `@znova/sdk/decimal` inlined by zn-build (`logic.files` entry `@znova/sdk/decimal`); `import()` found with the TypeScript scanner; sales example gains `cancel` (`reason`) and uses the library. HTTP `children` nested creates specified, not built |
| Tooling: generated code map (`tools/code_map.py`), rust-analyzer LSP; CI on GitHub-hosted runners | merged (#11, e72e5e9); CI moved off the VM runner 2026-11-22 |
| Decisions: views are structure plus templates, reports (Typst) and mail, no fixed line limit | merged (#13, b0fb008) |
| Batch C: install/upgrade executor (`zn-install`) | merged (#19, 94aeaa7, reviewed three times): `crates/zn-install` (decisions 5 "The install executor", 7.1 install tables and role records): modules from `ZN_MODULE_PATH` (replaces `ZN_MANIFESTS`), bundle checks, the schema planned once per database (`zn_schema_release`, dev flag in `zn_flag`), per tenant role records, recomputes and `zn_module`; zn-server startup installs only through it, `load_registry` logs warnings and refuses a dev build (`ZN-H436`); `ZN-M070`-`ZN-M083`; the migration lock now polls (a blocking wait deadlocked with `CREATE INDEX CONCURRENTLY`); `installed_after` follows owner renames by stable key (Rust and SDK); removal and downgrade need `Options::downgrade` (`ZN-M084`/`M085`), a release is recorded `expanding` first and resumes only toward its own target (`ZN-M086`), dependent stored computes recompute in dependency order |
| Batch C: module `base` (`modules/base`) | merged (#20, 01c65e9): models user (the principal; admin-only writes), role, company, currency, country, language, unit, unit_category, user_preference (language, and dock, widgets, windows, panes as json; each user edits their own); roles `base:user`, `base:admin`; users read the companies they belong to (`id in $ctx companies`) and colleagues sharing one; logic constraints (ISO code formats, decimals 0-6, BCP 47 tags, unit factor above zero, the user's company among their companies) and the `currentUser` default, tested under node:test; shipped data (`data/*.json`, decisions 5 "Shipped data", regenerated by `tools/base_data.py`, sources and licences in DEPENDENCIES.md "Data sources"): 155 currencies, 249 countries, 50 languages (English active), 6 unit categories, 29 units (time based on the second); `modules/data_check.ts` with negative fixtures in `modules/data.test.ts`; CI: `pnpm build:modules --frozen` with no diff, `zn check` over modules/ and base's compiled access per role and operation in `crates/zn-engine/tests/modules.rs` |
| Batch C: logic wiring | merged (#22, 8251ed1; reviewed): `zn_runtime::SourceMap` maps stack frames through `logic.files` (an inlined library's first line shifted by its binding); `ColumnType::F64` documented as datetimes only; `zn_auth::Principal.tz`, `zn_auth::credential::{rename, remove}` (in the write's transaction), the server's principal reader (`principal.rs`) and time-zone cache (`zones.rs`, `Db::zone_offset`); `check_pool` refuses a role that owns or can `SET ROLE` to an owner, superuser or `BYPASSRLS` role (`PoolRole::escalation`); session-tenant probe tested; `ref_many` error pointers keep the sent positions. `crates/zn-logic` (owner-approved home of logic execution; batch load, values and calendar moved from `zn-install`, plus logic JSON, the runtime holder, `plan`, `prepare`, `effects`). Server write path on `zn-logic` (`records/apply.rs` Writer: defaults, computes, insert, logic constraints `ZN-H422`, credential sync), nested `children` creates; action endpoint `POST /api/v1/models/{model}/actions/{name}` (`action.rs`, `args.rs`, `ops.rs`), password route (`password.rs`), `serve` compiles the logic and reads principals from the declaration (`ZN-H437`). Tests on the spec examples (`tests/common/shop.rs`, `tests/logic.rs`). `tests/actions.rs` and `tests/principal.rs` (a spec-example user signs in and reads records; the credential follows login changes, deactivation and deletion). |
| Batch C: the `zn` CLI (`crates/zn-cli`) | merged (#28, 103925d; unit tests for every command, SDK node:test for `tests.ts`/`test-engine.ts`/`zn-test.ts`; on Postgres `tests/database.rs` (plan, migrate) and `tests/tenant.rs` (tenant create with the real base and `{"$key": "base.eur"}`: refused before `zn migrate`, a failed run resumed on the same tenant, the token sets the password once and ends, `zn tenant token` reissues); `tests/modules.rs` runs `zn check` and `zn test` over modules/ in CI (the rust job has the pinned Node); `zn_server::local` (the in-process router for tools) and `zn_server::logging` keep axum and tracing-subscriber behind zn-server; `Control::create_tenant_with_host`): `zn new module\|model`, `build`, `check` (engine checks plus the bundle loaded in QuickJS, findings with file and line), `test` (logic tests in QuickJS against the bundle), `plan`, `migrate`, `serve`, `tenant create` (only on the installed release; resumes a run that stopped before the user), `tenant token`; codes `ZN-C701`-`ZN-C710` |
| Batch C: shipped-data loader and executor follow-ups | merged (#27, 523e9cb; tests against Postgres 18: base reference data per tenant once, upgrade keeps tenant edits and deletions (a deleted record whose key is still shipped is skipped, never recreated), `ref_many` links follow a release unless the tenant changed them, a field left out of a shipment keeps its baseline, `$key` to no record refused before anything applies, busy table lock retried until free): `zn_install::shipped` (read, check like `modules/data_check.ts`, load per tenant through `zn-logic`, `zn_module_data`, `record_id`), recompute on `zn_logic::Plan` and the runtime holder, `40P01` retried like `55P03` (executor and framework-migration runner), `ZN-M088`-`ZN-M090` |
| Batch C: per-tenant failure isolation and data-step retries | merged (#32, 9443d7f; tests against Postgres 18: two tenants, one holding a unique value the release ships, the other upgrades and serves while the held one gets `503 ZN-H426`, the fix and rerun release it; every tenant held on a broken logic constraint; a locked shipped row (`55P03`) fails with one try and loads with retries): a tenant whose shipped data fails (`ZN-M089`/`M090`) is held in `zn_tenant_hold` (`install-0004-hold`, `zn_install::hold`) and the run carries on with the others; the server refuses only the held tenant's requests (`ZN-H426`) through `zn_server::admission::tenant_admission`, the one check every channel calls (holds a required `AppState` argument, in a swappable cell); every tenant held refuses the start (`ZN-H439`) and fails readiness; a hold holds back the contract, and a new target while tenants are held is refused (`ZN-M091`); each module's data load, the role records and each recompute page are retried after `40P01`/`55P03` (`zn_install::retrying`, a new `Load` per try) Follow-up: the contract gate reads holds only for the tenants of the run while the contract is database-wide; read every tenant's hold (a control-side listing) before contracting or moving to a new target. |
| Contract: `Ctx.user` is `Option<i64>` (runs as a role, for zn-jobs) | merged (#31, f6fa3c7): with no user every condition on `$ctx user` keeps rows out under any operator and negation (decisions 4 "Filters", 7.1); `crates/zn-engine/tests/no_user.rs` (per operator and shape, trees, record rules, errors, a property check that no user never matches more than any user); callers: zn-server `caller.rs` (`Some(principal.user)`), `zn check` type-checks with no user. Review fixes: `Compiler::denying_filter` (flipped polarity) for `immutable_when`, `Ctx::role_run` as the one role-run constructor (`None` without companies), no stand-in value bound, `not` of a constant folded, `Registry::load` proven to refuse every broken-segment shape (`findings.rs`, `disabled.rs`); `Ctx` sealed (private fields, accessors, constructors `for_user` and `role_run` only; `Caller::new` returns `Option`) |
| Batch D: jobs and schedules (`zn-jobs`) | merged (#26, 31f5b34; decisions 2.3). Contract done: manifest `schedules` (`defineSchedule` in `schedules.ts`, `zn_engine::cron`, registry `Schedule`, `zn check` `ZN-E188`-`ZN-E191`), sales example `expire_quotations`. `zn_sql::queue` (queue statements and tables) and `zn_auth::sweep` done. `crates/zn-jobs` done and green against Postgres 18 (enqueue with keys, leases of handled kinds only, retry with backoff, dead letter, lease loss rolls back, a run never outlives its lease (deadline before the lease end, statement timeout, dropped transaction), panic left to its lease, a failing tick never holds back due jobs, schedule tick once per due slot, framework kinds as the framework only, purge; `ZN-J701`-`ZN-J707`); PR #26 review fixes in. Worker and schedule runner in zn-server merged (#30, 5f0027d): queue migration at startup, `zn:sweep` with the sign-in machinery's own settings, module schedules a page at a time as their role on `Ctx::role_run` (no user; SDK `Params.user: string | null`, base `currentUser` refuses a null one), the first update or delete of each page record re-checks the page filter (later writes and records off the page go through the scope only), failures judged by code (a schedule whose model is not installed is buried), firings skipped while their kind is pending, suspended tenants framework work only (`Control::tenant_activity`, `zn_jobs::Admit`), its own pool (`ZN_JOBS_WRITERS`), a shutdown grace (`ZN_JOBS_GRACE`), built before the listener binds (`ZN-H440`), `ZN_JOBS=on|off`; every tenant goes through `zn_server::admission::tenant_admission` (a held tenant, like a suspended one, gets its sweep but no module schedule tick or lease until admitted; decisions 2.3 "Held tenants"). Next: review item E follow-ups |
| Batch D R1 (egress half): `zn-egress` | merged (#36, 4ee683b; decisions 7.2 "Egress", 10): `Egress::send` to `Destination::Public` (https only, DNS once, every answer checked against the blocked ranges incl. mapped, SIIT, NAT64 and 6to4 forms, pinned connect, certificate for the name) or `Destination::Operator` (a deployment origin, may be private, own CA); redirects by hand (at most 3, re-checked, sensitive and credential headers dropped across origins); `Limits` (connect, read, total, body cap, content types); reserved headers; `connect_checked` for SMTP; logs by origin only; 48 unit tests plus integration tests against a local HTTP/HTTPS server with a run-time test CA, no external network (`tests/http.rs`: operator reaches it, public never does, resolver answers checked, redirects, caps, timeouts, `connect_checked`; `tests/tls.rs`: own-CA trust, unverifiable certificates, handshake inside the connect timeout; `tests/logs.rs`: no path, query, header or body in the logs); `Limits::any_content_type` also accepts a response without one; `ZN-G801`-`ZN-G820`; deny.toml wrappers (hyper, hyper-util, rustls, tokio-rustls, rustls-platform-verifier, aws-lc-rs, rcgen; socket2 only under tokio and tokio-postgres; reqwest, ureq, isahc, curl, attohttpc, surf and hickory-resolver banned); `Debug` of requests, hops and URLs shows origins only and the check_repo rule 12 gate. No longer waiting on the owner: the master key is a key file (owner, 2026-11-25; decisions 4 "Platform choices"), so the zn-secret slice is buildable (queued), and rule 12's gate covers every outbound socket, not only HTTP clients. Follow-ups: secret-reference header values once zn-secret exists; per-address connect budgets (Happy Eyeballs); a connection pool keyed by checked address and HTTP/2 when a measured caller needs them; the hardened image must carry the system CA bundle |
| Fix: insert `RETURNING` order | merged (#37, d22725e): Postgres does not document the order of `RETURNING` rows, so `zn_sql::render::insert` with `returning` and more than one row is a `MERGE ... ON FALSE` (Postgres 17 or later) over a numbered `VALUES` list returning each row's number first (one row stays a plain `INSERT` returning `1`), and `Tx::insert` puts the rows back in insert order by number (`ZN-S322` when they do not match); the record API create and the shipped-data loader rely on that order. Tests: renderer shapes, the matching on shuffled rows, 600 rows against Postgres 18, unique, reference and check errors keep their SQLSTATE and constraint |
| Security fixes 1 (audit 4.1, 4.3, 4.4) | merged (#39, 56b8c58): (1) sign-in limiter: networks counted at /32 and /24 (IPv4) and /64, /56, /48 (IPv6), all or nothing, a full map evicts its least recently used bucket instead of refusing everyone, logins kept as keyed 16-byte digests, refilled buckets dropped a few per attempt, `limiter_capacity` at least 4 (`zn_auth` limiter; flood of one /48 at the defaults leaves other networks signing in); (2) a caller's filter or sort naming a secret field or a relation into an unreadable model (incl. sorting on a `ref_many`/`children` into one) gets byte for byte the `ZN-F201` of a missing field, fix lists only what the caller may use (`crates/zn-engine/tests/access.rs`); (3) Postgres TLS in `zn-sql` (decisions 7.3): `sslmode` `verify-full` (default off this machine) or `disable` (only on it, `ZN-S370`), `sslrootcert` file or `system`, rustls connector, verify-full needs a TCP host name (`ZN-S375`), `ZN-S370`-`ZN-S375`; opening a connection is bounded as a whole by `connect_timeout` per host (`ZN-S320` "timed out"); `tests/tls.rs` through a TLS proxy (test-time CA, upstream through zn-egress) to the dev Postgres: verify-full reaches it; another CA, the system roots, a name not in the certificate and a server without TLS are refused; a server that accepts and stays silent (with TLS or without) times out. Follow-ups: channel binding, client certificates, a CI Postgres with TLS on; make reads consistent with errors: read and search return `"orders": []` for a `children`/`ref_many` field into a model the caller cannot read, while a filter or sort on it says the field does not exist (decisions 7 "Unreadable looks missing in errors") |
| C3: per-lane limits, writer wait, cancel on drop | merged (#44, 6e0a06e; branch `feat/db-limits`; decisions 8 "Limits per lane"): zn-sql `db/limits.rs` (`Limits` as startup options for every lane, read back once per connection with `server_version_num`: other values `ZN-S326`, a server older than 18 `ZN-S328`; `Waits`, `Opening` in the `BEGIN` text with no statement more; `DbConfig::requests|jobs|install|check|check_requests|check_jobs`, the decisions 8 defaults as named constants) and `db/lane.rs` (point readers shared and never cancelled, range reads on leased scanners, writers; waits bounded by `Waits::connection` with a per-tenant share, `ZN-S327`; a dropped `Tx` or range read aborts its connection's driver so the socket closes with the statement in flight and the backend stops within the client check; single-flight reader reopen, 100 ms to 5 s full-jitter backoff, `ZN-S320` fail-fast; `Db::lanes` metrics); `DbError::Ended` (`25P03`/`25P04`/lost inside a transaction); `Control::connect_with`, `Admin::connect_with` (`Admin::connect` stays unbounded for test setup). zn-server: the `ZN_DB_*` settings, request, job and install pools (13 connections per process, owner question 3), `check_requests` against `ZN_REQUEST_TIMEOUT_MS` at start, `ApiError::db` answers `503 ZN-H452`/`ZN-H453`, `409 ZN-H454` with `Retry-After`, `503 ZN-H419` for an ended transaction, each API request in a span with its route; the job batch is the tenant's share. zn-cli pools on the install bounds; zn-install retries with jitter, DDL `lock_timeout` 3 s with five retries (zn-schema `LOCK_TIMEOUT_MS`). Gate: `tools/check_repo.py` limits check. Tests: unit (limits text, every `check` refusal at and past its limit, `Opening` text, readback mismatch, version 179999 vs 180000, the fair gate, backoff, mapping rows), live `crates/zn-sql/tests/limits.rs` (each lane's settings as applied, a 3 s point read ends at 2 s with the reader answering right after, a dropped range read and a dropped transaction stop on the server within 1.5 s, a held row fails a write in 2 s, every writer leased refuses after 1 s, a tenant at its share waits while another gets the last writer, scanners shared per tenant, an opening for one transaction, idle and overlong transactions ended, five callers on a closed reader reopen once) and `crates/zn-server/tests/limits.rs` (a held-up search never delays a form read, open loop; `409 ZN-H454`, `503 ZN-H452`, `503 ZN-H453` with `Retry-After`); `roundtrips.rs` budgets unchanged. Next: F1 job fairness on `Opening` and `DbConfig::jobs` (one statement fewer per job). Review fixes (rev44): a census per leased lane bounds refills and lazy opens to the lane size; a returned connection wakes only its tenant's waiters; concurrent failed opens double the backoff once; the `Migrator` opens on the owner bounds (statement bound off) and closes its socket on drop; a read's `55P03` is `DbError::ReadLocked` (`503 ZN-H452`), a connection lost at `ROLLBACK` `DbError::Ended` (`503 ZN-H419`), a server of 16 or older `ZN-S328`; every retry runner sleeps the jittered `Retry::wait`; zn-auth answers `Retry-After` from `DbError::retry_after`; the zn-testkit pool has 3 scanners (7 connections, `max_connections 300` in CI and `dev/compose.yaml`); the gate catches aliases, raw opens and early test modules. Review fixes (rev44b): a connection lost at `COMMIT` is `DbError::CommitUnknown` (`ZN-S329`, `503 ZN-H455` with no `Retry-After`: read before repeating; owner question 4, idempotency keys, comes later), a `COMMIT` the server refuses keeps its connection, a `BEGIN` on a dead idle writer drops it before opening a new one (live: a full 1-writer lane recovers), a lease's wait and open share the connect bound, `LaneStat.open` is real for the readers, `ApiError` carries `Retry-After` from `DbError::retry_after`; the limits gate matches paths not calls (function references, `r#`, `<T>::`, `type` and cross-file aliases), blanks nested comments, fails closed on a test module that never closes and refuses tokio-postgres's own connect outside `db.rs`; CI checks `max_connections` is 300 after the restart. Review fixes (rev44c): merged main (#43, #46); the `COMMIT` runs in its own task so a cancelled caller never cuts it short, and a request past its deadline after its `COMMIT` was sent answers `503 ZN-H455` (`CommitWatch`; live in zn-sql and through the API); the gate catches `<path::DbConfig as Trait>::` and generic `type` aliases. **Release note:** the DDL lock text in every plan script changed (`SET lock_timeout = '2000ms'` to `'3000ms'`), so every plan SHA changes: approvals of R2/R3 plans (`--confirm-risk <sha>`) issued before this upgrade must be issued again. |
| Contract C1a: formula `Expr` in the query model | merged (#43, f2ebdba; branch `feat/formula-expr`; unit tests in `render/tests/expr.rs`, live tests in `tests/formula.rs`): `zn_sql::query` `Rounding`, `Expr`, `Related`, `Rows`, `Sum`, `Recompute`; `Insert` gains `alias` and `computed`, `Update` gains `computed` (every literal in the workspace passes empty lists); `render/expr.rs` renders exact decimal arithmetic (division by `div`/`mod`, never `/`; `half_up` as `round`, `down` as `trunc`, the other modes and every division in `OFFSET 0`-fenced subqueries), same-row formulas inside the `INSERT`/`UPDATE` that writes their inputs, and `render::recompute` / `Tx::recompute` (one statement per owner model and formula group, unchanged rows not written, `version` untouched); `Expr::Col` carries the column's declared type (`Stored`) so a same-row formula reads a new value as stored; `MAX_EXPR_NODES`, `MAX_EXPR_FENCES`, `MAX_STATEMENT_NODES`, `MAX_LITERAL_DIGITS`; `ZN-S311`-`ZN-S313`. C1b fills `Stored` from the field kind. Not wired into the server yet (C1b, C4). Open item for C4c: `Recompute` with `rows` TRUE stays allowed in zn-sql (it recomputes every row of the tenant); the 10,000-row fan-out cap of decisions 4 sends a larger recompute to a job |
| Contract C1b part 1: formula rounding `mode`, SDK, shared vectors | merged (#50, b5abe19; branch `feat/formula-sdk`): manifest `mode` (`half_up` default, written only when not the default) on `mul` with a scale, `div` and `round`, refused elsewhere by the schema and by `zn check` (`ZN-E272`, also an explicit `half_up`); formula scale at most 255 (`MAX_FORMULA_SCALE`, zn-engine `MAX_SCALE`); zn-engine `OpNode.mode: Option<Rounding>`; SDK `times(x, scale, mode)`, `div(x, scale, mode)`, `round(scale, mode)`, a wrong argument count refused (`ZN-M047`), the bundle's evaluator cuts by the mode. `spec/vectors/formula.json` (3,040 ops, 320 formulas; scales up to 255) generated by `tools/formula_vectors.py` (Python `decimal`, checked against exact fractions inside the generator), gated by `tools/check_repo.py` (byte for byte) and passed by `@znova/sdk/decimal` and the bundle's evaluator (`packages/sdk/test/formula-vectors.test.ts`). The Rust and SQL consumers are `formula-engine`'s (C1b part 2) |
| C1b part 2: formula scale checks, engine compile, Rust evaluator, SQL on the vectors, delta recompute | merged (#56 in the earlier private repository; with the 2026-12-05 scale amendment; decisions 4 "Formula scale checks, compile and the Rust evaluator" and "Delta recompute"): `zn_logic::decimal` (`Dec`, `Big`: own exact decimal, base-10^9 limbs, Knuth division, the six cuts, Postgres `numeric`'s range) and `zn_logic::formula` (`eval`, `eval_into`, `RowSource`, `Fault`) pass every `ops` and `formulas` vector, and `zn-sql/tests/formula.rs` renders and runs every vector on Postgres 18 as `zn_app` (the hand-built table is gone); `zn check` refuses a formula whose result scale does not fit its field (`ZN-E270`, `ResultScale`, `Formula::scale`), one over 32 literals, 256 rendered nodes or 32 fences with the same-row formulas it reads inlined (`ZN-E271`), a node scale above 255 (`ZN-E273`, was `ZN-E230`), and formula cycles (`ZN-E275`); the checks live in `check/formula.rs`; `Compiler::formula` (`compile/formula.rs`: `Stored` from the field kind, `Related` hops, `Sum` over children and links, non-stored formulas inlined) and `Plan::formulas` (compiled once, dependency order, nothing sent). Delta recompute: `zn_logic::formula::delta`, `zn_sql::query::Adjust` / `Tx::adjust` (one statement per 10,000 owners), the warning `ZN-E296` (a stored sum reading through a ref), and a 1,000-step property test against a full `Recompute` (`zn-logic/tests/delta.rs`). Nothing in zn-server calls `Compiler::formula`, `eval` or `Adjust` yet (C4c, C4d) |
| Authoring contract: one file per model, typed conditions, sandboxed build | merged (#40, c542d73; decisions 4 "Module authoring"; details in background item 5): SDK `model()` / `extend()` with sections, typed model ids, conditions interpreted from source (no module code runs while recording), actions with `when` (row-locked) and `writes`, access `follow`, `ZN-E230`-`ZN-E236`, `ZN-M047`-`ZN-M055`, `ZN-M092`-`ZN-M094`, `ZN-H427`; modules/base and the spec examples moved to it |
| Build hint: a `get` compute that is only arithmetic | merged (#6, 2319507; decisions 4 "Module authoring"; review rev6 fixed): `zn-build` warns `ZN-M111` with the formula that would run in SQL; `packages/sdk/src/arithmetic.ts` is an allowlist over the TypeScript syntax tree of the ZN-M092 parse (no new parser; only top-level `export const` `model()`/`extend()`; only the `@znova/sdk/decimal` helpers, no operators), confirmed against the manifest (`decimal`/`money` columns, the formula records through `recordFormulaSource` and fits the field's scale like ZN-E270); bounded (`MAX_HINTS` 50 per folder, `MAX_HINT_FORMULA_CHARS` 500, `MAX_HINT_DEPTH` 32; line numbers by a table), the parser's hint list checked entry by entry; the first warning channel of the SDK build (`BuildWarning` in `errors.ts`, `BuildResult.warnings`, printed by `cli/build.ts` on stderr, no change to the manifest or the exit status); tests `packages/sdk/test/arithmetic.test.ts` |
| C5a: answer budget | merged (#45, 67c0d5c; decisions 3 "Answer budget"): cells counted before sending (`Read::cells`, `ZN-S332`), `related_limit`, no `ref_many` in the default selection; its refusals (`ZN-H450` for a big read, `ZN-H402` for a large `limit`) were replaced by pages in #48 |
| Fix: pin-project-lite | merged (#46, 4b11949): 0.2.19, every older version was yanked |
| Docs: owner's scale decisions | merged (#47, 4c1e4af): cell id ranges, partitioning, cross-tenant functions, migrations out of startup, routing, realtime, and no data caps (decisions 2.3, 3, 5, 7.1, 8, 11, 12; rule 18) |
| No data caps: pages, keyset cursors, show more | merged (#48, 44690e4; decisions 3 "No data caps", 7.1; details in background item 11): pages cut to the answer budget with `next`/`after` cursors (`ZN-H457`), related lists paged per field, company sets of any size, operator settings `ZN_ANSWER_CELLS`, `ZN_PAGE_MAX`, `ZN_RELATED_PAGE_MAX`, `ZN_COMPANIES_INLINE`, `ZN_CURSOR_MAX_BYTES` |
| F1: job fairness across tenants | merged (#54 in the earlier private repository, 72c5b83; decisions 2.3, 8, 12): `crates/zn-fair` (fair semaphore: a cap per key, a key at its cap never holds up another, grows before acquires); zn-jobs slots on it (one per job writer, `ZN_JOBS_PER_TENANT`, `ZN-J708`), the loop in `serve.rs` (due tenants through `zn_due_tenants`, three resume markers moved only past tenants served and never past a half's own answer, a tenant at its share counted served for the job halves, no batch wait, the tick and the lease bounded but never the commit, `ZN-J709`/`ZN-J718`, jobs cut at shutdown released, `ZN-J710`); overdue rows bounded (ticks wait at most 2 s for a lock, failed ticks deferred, crons with no next firing parked, unknown schedules deferred, owed ticks settled by the ending job even when it panics, the window sized or `ZN-J720`); schedule state written by the install executor; missed firings of a held or suspended tenant run once on admission; the lease read once from two index-ordered branches (`jobs-0002-lease`; fixes the `deadline.rs` flake); spread firings (`ZN-J719`); 64-bit tick lock; full jitter; logs with code and digest only. Gates added: `crates/zn-jobs/tests/budget.rs` (a visit 10 statements, each job 5) and the plan gate `crates/zn-sql/tests/queue_plans.rs` (1,000,000 ready jobs: a lease of another kind and the busy check under 100 buffers; it found the busy check scanning the whole backlog, now `LATERAL ... LIMIT 1` probes). Server poll budget in `crates/zn-server/tests/jobs.rs` (idle 1 statement at 1 and with 1,000 more tenants, a page with a due tenant 2; `zn_server::jobs::due_listing`). `ZN_JOBS_DUE_PAGE` (100) and `ZN_JOBS_VISIT_MS` (10 s) are settings (`ZN-J721`, `ZN-H430`; decisions 2.3 records why the other constants stay). Among 1,000 tenants a due job runs within 2 polls (`crates/zn-jobs/tests/window.rs`). The tick enqueues its firings in one statement and writes its states in one (`queue::enqueue_all`, `queue::set_schedules`): 6 statements for new schedules, 8 for due ones, the same for 1 and 50 schedules (`budget.rs`). An owed tick runs when the at-share tenant's job ends or panics (`fairness.rs`; gauge `Worker::owed_ticks`); the bound of a schedule page full of at-share tenants is recorded in decisions 2.3. Next: merge #54. |
| Gates: zn-egress before its first caller (audit2 E1-E4, E6) | merged (#60, 85814cf; branch `feat/egress-gates`; decisions 7.2 "One answer for an unreachable public address", "Shared bounds", "Cross-origin redirects", "Operator blocked ranges", 12): a public destination that is blocked, unknown, refusing or silent answers one `ZN-G821` naming nothing (cause in the warn log); required `Caller` (Operator | Tenant) in `Request::new/get/post`, `connect_checked_for` (own `Tenant(i64)`); `Settings` (every limit named, ranged, tested at each edge): resolver slots 32 / 8 per tenant with a slot held until the lookup really ends (`resolve_hold` 30 s; `ZN-G822`), failed-name cache (60 s, 4,096 names, public only), requests 256 / 32 per tenant / 64 per origin / 16 per tenant and origin, 8 per origin reserved for the operator (`ZN-G824`), body bytes in flight 512 / 256 MiB reserved before reading with trusted-length allocation (`ZN-G823`), breaker per caller and origin (5 caller-independent failures, connect timeouts above 1 s only, 30 s + jitter, `ZN-G825`); a total timeout while connecting is `ZN-G821` too; cross-origin body resends and operator redirects off-origin refused unless allowed (`ZN-G826`); `Egress::with_blocked` (`ZN-G827`); `Egress::stats`; `tests/budgets.rs` (byte-identical answers, 1,000 sends against a 10 s resolver use 32 slots and the rest fail fast, a tenant at its share does not delay another, a cache hit costs no lookup, shares at the limit, 16 x 8 MiB downloads through 16 MiB with resident memory measured, breaker open, refuse, trial) and the log canary extended. E5 (connection reuse) stays with AI egress (ai-design 7.3). Next step: expose `zn_egress::Settings` as `ZN_EGRESS_*` server settings (range-checked, CLAUDE.md, decisions 8) when the first caller (mail, webhooks, AI, files) builds an `Egress` |
| Mail M0-C1: effect jobs | merged (#58, 726985e; branch `feat/effect-jobs`; decisions 2.3 "Effect jobs", 12): `zn_jobs::EffectHandler` (claim in its own transaction on a writer slot, perform with no transaction on an effect slot, record always, even after a lost lease), `Finish::Done`/`Later` (`zn_sql::queue::later`: no attempt spent, at most a week, `ZN-J713`), `OutcomeSink`, `EffectKeys` (a stable key per unit for the receiver's deduplication; at least once), record tried 3 times then `ZN-J714`, `ZN_JOBS_EFFECTS` 64 and `ZN_JOBS_EFFECTS_PER_TENANT` (`ZN-J715`, `ZN-H430`, `Worker::effects`), caller-carrying `zn.*` kinds (`enqueue_caller` host only, `ZN-J716` on the module path, the user reloaded through `Callers`, `ZN-J717`; the server's reader is the sign-in principal reader, `zn_server::jobs::enqueue_for`), held or suspended tenants run no effect or caller kind. Review fixes on #58: effect keys from the unit's own identity (never its claim position), every effect phase holding a writer slot pays the owed tick, a claim with no writer slot or connection within its bound is put back with its attempt given back, the record's slot wait inside its visit bound, record panics caught, `MIN_LATER` (1 s), last-attempt units stay the handler's (documented), the effect lease pipelined with the plain one (11 statements in 8 for an idle visit with both kinds), the caller reload budgeted (3 in 1). Tests `crates/zn-jobs/tests/effects.rs`; effect budget in `tests/budget.rs` (20 statements in 16 round trips, the same at 1 and 100 units). The record's finish rides its `COMMIT` since MR-5 (the claim keeps its own `COMMIT`: its statements are the handler's). Next: mail M0-C2 (partitions), M0-C3 (egress TLS and DoH), M0-C4 (TypeScript manifest and SDK). |
| Gates: fair shares and bounds in zn-auth and zn-runtime | merged (#61 in the earlier private repository, a548b23; audit2 C1, C3, C4; audit 2.3, 3.4 partly, 4.8; decisions 2.1, 7.1, 8, 12): the principal cache sharded per tenant (a forget of one tenant never discards another's put; `forget_tenant` empties one shard, `forget_user` scans one) and bounded in bytes and entries (`ZN_AUTH_CACHE_BYTES` 256 MiB, `ZN_AUTH_CACHE_TENANT_BYTES` 32 MiB, `ZN_AUTH_CACHE_TENANT_ENTRIES` 12,500; a tenant at a budget evicts its own least recently used through an ordered index, an entry too large is only not cached, never refused; a prune never removes a shard a put or forget holds); sessions touched once 10 % of the idle window has passed (`ZN_AUTH_TOUCH_PERCENT`; a read inside it writes nothing, cached or not); the hash pool on `zn-fair` with a share per tenant (`ZN_AUTH_HASH_PER_TENANT`, `ZN-A532`), locked logins pass the same admission, and `failure_floor` covers `ZN-A505`/`ZN-A532` (closes the batch B follow-up); `/auth/me` lists `ZN_COMPANIES_INLINE` companies with `companies_count`, `companies_more` and the keyset cursor `companies_after`; sandbox calls carry the caller's deadline (`ZN_LOGIC_DEADLINE_MS`; `ZN-L609` expired in the queue, `ZN-L611` late at submit), a call whose caller is gone never runs, a tenant queues at most `ZN_LOGIC_QUEUE_PER_TENANT` calls per engine thread (`ZN-L610`), a running call gets `min(its CPU limit, deadline - now)`, and a request's logic calls take the request's deadline when earlier (`zn_logic::runtime::within`); `Pool::stats`, `Auth::cache_stats`, `Auth::hash_stats`; `zn_testkit::fairness`. NQ 2's company caps dropped (owner: no cap). |
| R1 + R3: recompute page size setting and the page row lock | merged (#4; decisions 5 "Recompute pages", 12): `zn_install::PageRows` (`crates/zn-install/src/pages.rs`), `ZN_INSTALL_PAGE_ROWS` (2,000 by default, chosen by the benchmark; 1 to 10,000, `ZN-M110`) read by the server's start, `zn migrate` (`--page-rows` overrides it) and `zn tenant create`; a recompute page locks its rows as it reads them (`FOR NO KEY UPDATE`, id order) and waits for a held row at most `ZN_INSTALL_PAGE_LOCK_MS` (`zn_install::PageLock`, 500 ms or a quarter of `ZN_DB_LOCK_TIMEOUT_MS`, below it, `ZN-M112`), then rolls back and is retried with the same total patience, so a user's edit of a row it holds gets no `409` while the page's compute and write stay under about 1.5 s (pages near 10,000 rows weaken this: 1.1 to 1.5 s measured); it splits its write when its values pass 65,535 bind parameters; each tenant reports its pages, longest page and compute call and lock retries (`Paging`, logged and printed by `zn migrate`); the benchmark `crates/zn-install/examples/recompute_pages.rs` (1,000,000 rows, page sizes, with and without the lock, longest compute per page size). Tests: limits of both settings in zn-install, zn-server and zn-cli; a page waits for an edit in flight and computes from it; an edit of a row a waiting page holds gets no lock timeout; statements per page the same at 1 row and a full page, one more per extra write part (`zn_sql::meter`); a page past the 1 s compute deadline (wall time) stops the run with `ZN-M081` and the next run resumes there (since replaced: halve the page, then hold only the tenant, row "Recompute deadline"). Follow-ups: pages sized by work (200 to 500 ms) instead of rows, proposed in the PR; one statement less per page if zn-logic builds a batch from rows already read; the runtime's docs still call its wall-time deadline a CPU deadline (decisions 2.1, the `ZN-L601` row) |
| R2 + RT-8: skip tenants already up to date, a one-thread install pool | merged (#8, 9aa462b; branch `feat/startup-skip-unchanged`; decisions 5 "Tenants already up to date", "The data half's engine pool"): the control table `zn_tenant_sync` (owner only, migration `install-0005-sync`, `crates/zn-sql/src/control/migrator/sync.rs`) holds the key of the target each tenant last finished (`crates/zn-install/src/sync.rs`: code version with the SHA-256 of the data half's own sources, demo flag, sweep schedule, every manifest SHA-256, every shipped file a run loads); a run finds the tenants already up to date in one statement, reads holds only for the others, forgets their targets before moving them and records the ones moved in one statement at the end; `Outcome::holds` and `Outcome::skipped` (server start and `zn tenant create` use the run's holds; `zn migrate` prints the skipped count; `zn migrate --all-tenants` moves every tenant after an older binary or a restore; the ZN-H434 start check covers `zn_tenant_sync`); the data half's engine pool has one thread and the bundle checks run off the async thread. Measured (`crates/zn-install/examples/start_tenants.rs`, 1,000 tenants): nothing to do 22,006 statements and about 5 s before, 7 (one more per 10,000 tenants) and 21 ms after; a full walk 3 statements more; peak threads 6 before, 5 moving every tenant, 4 with nothing to do. Tests: `crates/zn-install/tests/skip.rs` (nothing to do: the same 7 statements at 1 and 4 tenants; n tenants moved: 9 plus 22 per tenant, `--all-tenants` one less; manifest, logic only, module added, new tenant, another key, a run stopped part way), shipped data (a changed data file, demo files, a held tenant never skipped), the key's unit tests. Follow-ups: bounded parallel tenants under the migration lock (R5, proposed in the PR) |
| Recompute deadline: halve the page, then hold only the tenant (option B) | merged (#19, fc2c35f; branch `feat/recompute-halve-hold`; decisions 5 "Recompute pages", "A page past the deadline"): a recompute page whose compute call runs past the logic deadline (`ZN-L601`) is rolled back and tried again at half its rows on a fresh runtime (`zn_install::recompute::halve`), the size staying halved for the rest of that compute group's pass over the tenant, so a pass meets the deadline at most log2(page rows) + 1 times; a page that held one row on its first try gets one more try on a fresh runtime (`Paging::second_tries`); a page of one row still past it holds only that tenant (`ZN-M130`, through `zn_tenant_hold`: refused with `ZN-H426` on every channel) and the run moves the others; a later run that moves it releases it (same target: resumes at the row; fixed module: recomputes from the start). `Paging::halvings` per tenant (logged, printed by `zn migrate` with each hold; a held tenant's pages are logged with its hold); the deadline is the operator setting `ZN_INSTALL_COMPUTE_MS` (`zn_install::ComputeDeadline`, 1,000 ms, 1 to 30,000, `ZN-M131`; `zn migrate --compute-ms`, the server's start, `zn tenant create`); the held-tenant messages of zn-server now say "could not move its data". Round trips: a page that fits unchanged, a try past the deadline 5 statements in 4 round trips (BEGIN, locked read, batch read, ROLLBACK), counted exactly with `zn_sql::meter`. Tests: `crates/zn-install/tests/deadline.rs` (halving 8 to 4 to 2 kept for the pass and not for the next tenant; one row held while the next tenant moves in the same run, held again by the same target, resumed and released after the row is fixed; released by a fixed module; the budget; a one-row page's second try sends what a halved page sends; all at a 200 ms deadline), unit tests of the halving bound, the error mapping, the hold decision and the `zn migrate` lines. Follow-ups: the P1 hold-drop command, halve on `logic.memory` (both in the next row). |
| Releasing a hold; a page out of memory halves | done (#21; decisions 5 "Releasing a hold", "A page past the deadline"): `zn tenant release <host> --reason <text>` (`zn_install::Executor::release_hold`, `crates/zn-cli/src/tenant/release.rs`) marks the tenant's hold released (`zn_tenant_hold.released_at`) and writes the audit record (`zn_tenant_hold_release`, append-only for the application role through the new `DdlOp::AppendOnly`: code, message, held at, reason, `$USER` on the machine, the `session_user` role through the new `DefaultExpr::SessionUser`, the database's time) in one transaction as the application role, taking the migration lock with one try (`Migrator::try_lock`, new) and refusing before the migration is applied; the tenant stays refused on every channel until the next run moves it, but its hold no longer holds back the contract (`ZN-M091`), so a fixed module reaches it; a run that holds it again clears the release. Framework migration `install-0006-hold-release` (R0). Refusals `ZN-M132` (not held, or already released), `ZN-M133` (reason or operator empty or over 2,000 characters), `ZN-M134` (an install run holds the lock, or the migration is not applied yet). `logic.memory` (`ZN-L602`) on a recompute page now halves, second-tries and holds like `ZN-L601` (`InstallError::PageLimit`, `PastLimit`). Round trips counted exactly (`RELEASE` in `crates/zn-install/tests/release.rs`). Tests: `tests/release.rs` (with the upgrade from `install-0005` and the append-only grants), a memory case in `tests/deadline.rs`, the CLI round in `crates/zn-cli/tests/tenant.rs`, `Migrator::try_lock` in `crates/zn-sql/tests/control.rs`, unit tests of the text bounds, messages and the migration. Since: a control or invisible character (control characters, U+2028/U+2029, format characters) in `$USER` or the reason is refused before anything connects (`ZN-C711`), so no line of the audit record or the output can be forged; a hold's message (which can quote a module) is printed with those characters escaped by `zn tenant release` and `zn migrate`, and `zn tenant token` escapes `$USER` and the login in its log line. |
| RT-3: one install per module version, one runtime per tenant | merged (#22, b17decc; branch `perf/runtime-build-once`; decisions 2.1 "One install per module version, one runtime per tenant"): `zn_runtime::Pool` installs a module for every tenant (the registry holds one version per module: it grows with modules, never with tenants), an install of the loaded version and bytecode runs no trial and installs at the same time share one trial (`crates/zn-runtime/src/pool/flight.rs`); `zn_logic::Runtime` installs a bundle at the first call into its module from any tenant, one load at a time and each caller only until its own deadline, answers a failed load from memory for a window of 1 s doubling up to `ZN_LOGIC_LOAD_BACKOFF_MS` (30 s; `loads_expired` counts loads a caller stopped waiting for; only `logic.load` for good, never `logic.memory`; a runtime the host cannot allocate is `logic.unavailable`), and no longer reads the registry per call; each tenant still gets its own runtime, built from the shared bytecode on its thread; a runtime that hit a limit is still discarded and rebuilt (`ZN-L601`). `PoolStats::builds`, `trials`, `trials_shared`, exported as `zn_logic_loads_total{kind}`. Builds for N tenants of M modules: 2·N·M plus a trial per concurrent first call before, N·M + M after; tests count 1 trial and 1 runtime for 16 concurrent first calls, and one registry entry per module for 1,000 tenants. |
| RT-1: runtime cache by memory | merged (#30, 7f72f09; branch `perf/runtime-cache-by-memory`; decisions 2.1 "Runtime cache by memory", 12): kept runtimes accounted by measured memory (`LogicInstance::memory_held`) against one budget for the whole pool (`crates/zn-runtime/src/pool/cache.rs`; `ZN_LOGIC_MEMORY`, 4 GiB), least recently used idle runtimes of any thread evicted (other threads' through an inbox), a share per tenant (`ZN_LOGIC_MEMORY_PER_TENANT`, an eighth) whose own runtimes go first, growth too fast to measure caught by a re-measure once a tick, `ZN_LOGIC_THREADS` (cores up to what the budget holds) and `ZN_LOGIC_IDLE_MS`; `PoolConfig::max_per_thread` removed; gauges `zn_logic_runtimes`, `zn_logic_runtime_bytes`, `zn_logic_runtime_bytes_unfreed` and `zn_logic_evictions_total{reason}`; bench `zn-runtime/pool_call` (baseline seeded from the PR's first CI perf run: 24,298 instructions and 10 heap blocks a call). 100 tenants round robin: 1.00 builds a call and p50 0.89 ms before, 0.10 a call (10 rounds) and p50 77 us after; 1,000 tenants the same |
| MR-7: recompute page time budget | merged (#33, 767fba8; branch `perf/recompute-page-budget`; decisions 5 "Recompute pages", "Page budget"): `zn_install::PageBudget` (`ZN_INSTALL_PAGE_BUDGET_MS`, 500 ms or a quarter of `ZN_DB_LOCK_TIMEOUT_MS` if shorter, 1 to 60,000, `ZN-M145`; `zn migrate --page-budget-ms`, the server's start, `zn tenant create`): a page timed from its locking read to its commit past the budget commits what it did and the next pages take half the rows it held, four calm pages (within half the budget) double them back up to the ceiling the compute limits left, a page of one row only counts; each statement of a page of more than one row runs under the page lock wait plus the budget, at most `ZN_DB_LOCK_TIMEOUT_MS` less 1 ms (in the `BEGIN` text), a cancel (57014) halves, a page of one row keeps the install bound (`Paging::overruns`, `growths`, `cancels`, logged and printed). No statement more per page. `zn_server::config::Config::install_options` builds the executor's options for the start, `zn tenant create` and `zn migrate`. Tests: `crates/zn-install/tests/budget.rs` with a scripted clock (`PageClock::Holds`, feature `test-clock`, gated by check_repo as a test-only switch; no elapsed-time assertion) and a sleeping trigger for the statement bound, unit tests of the pacer, the bound, the clocks and each setting at its limits (zn-install, zn-server config, `zn migrate`). |
| MR-5: one lease statement per visit | merged (#51, 5c27137; branch `perf/one-lease`; decisions 2.3 "Leases", "Effect jobs", *Round trips*): `zn_sql::queue::LEASE` buries the expired last attempts and leases the plain and the effect kinds, each set with its own limit, in one statement (`queue::Ask`, `queue::Leases`, `queue::lease_item` sent with the `BEGIN` through `Db::open`); a job's completion rides its `COMMIT` (`queue::complete_held`, `ZNV01` through `zn_guard` on a lost lease, so the `COMMIT` rolls back), an effect record's finish too (`queue::release_item`, unguarded), and a release or put-back is one `Db::write`. Measured with `zn_sql::meter`: an idle visit 9 statements in 6 round trips (10 in 8 before, 11 in 8 with effect kinds), a job 5 in 3 (5 in 4), an effect job 19 in 13 (20 in 16), a release 4 in 1 (4 in 3). The budget test was flaky (4 failures in 50 runs under load in the 2026-12-16 review: the two pipelined leases took a round trip more when the second went out after the first answer); `crates/zn-jobs/tests/budget.rs` now holds the new exact counts, and its two-job visit runs on one thread with both jobs gated in step (19 statements in 9 round trips exactly; on a pool of threads a preempted task read a whole round trip in one poll, 1 failure in 20 under load). A wave is in flight in `zn_sql::meter` itself and in the observability context (`meter::hold`, `zn_obs::db::hold`, per wave), and `Tx::commit` gives the tenant's share back before it answers (decisions 8 "Round-trip budgets as built"); every route budget of `crates/zn-server/tests/roundtrips.rs` unchanged. The budget binary passed 20 of 20 runs idle and 200 of 200 under load (three busy loops on two cores; 7 of 150 failed before the fixes). `fairness.rs` proves order by counters and gates, no elapsed-time bound. The plan gate measures the backlog kind in either set. No bench covers the path (`tools/bench-baselines.json`: zn-obs, zn-runtime, zn-server host, layer, line, listener; none sends SQL). Also fixed on the way: the zn-obs line queue test reported its refused late line as a drop about 1 run in 5 (the drain thread was still in its last round); it now joins the thread first. Follow-up: `crates/zn-sql/tests/queue_lease.rs` runs `LEASE` itself with a kind in both sets (ready jobs, a plain limit below the shared kind, expired leases): every job once, one attempt each; with the `NOT IN` guard taken out the answers are the same on Postgres 18 (`f` never returns a row `p` locked in the same statement), so the guard is a second line of defence, kept. |


## Next, in order (resume here)

**The improvement queue comes first (owner, 2026-12-14: "whatever is best for speed and good in design").** Each
item is its own pull request in the standard flow, with its docs in the same commit. One compiling Rust builder at
a time, a TypeScript builder beside it. Speed findings are measured before and after (statement counts, bench gate
numbers, memory); a cache or a rewrite is never built on a guess. What waits on the owner is listed once, in
"Waiting on the owner" below. Migrations and module version bumps no longer wait (owner, 2026-12-15; CLAUDE.md
"Autopilot mode").

Order of work:

1. **R1 and R3: recompute page size and the page row lock** (merged, #4). The page size becomes a named
   setting with a benchmarked default; a page now locks its rows, or writes only where the inputs still hold what
   was read, so a concurrent change is never overwritten.
2. **T1: a build hint when a `get` is only arithmetic** (merged, #6). Arithmetic belongs in a `formula`, which
   runs in SQL with no sandbox call; the build says so.
3. **R2: skip tenants that are already up to date** (owner approved the migration, 2026-12-15; merged, #8, 9aa462b, with RT-8, a
   one-thread install pool) at start and at deploy, with one statement instead of one per
   tenant. Bounded parallel tenants under the migration lock is a proposal inside the same pull request (fair
   share, load cap).
4. **CI-1, CI-2, CI-3** (merged, #7; with the daily advisory scan, routine RO1, in the same pull request). CI-1: a Rust build
   cache for the `rust` and `perf` jobs, keyed on the lockfile and toolchain, saved on `main` only. CI-2: lighter
   debug info, no incremental builds and only the needed toolchain components in CI. CI-3: a changes job so
   docs-only changes skip the slow jobs (a job-level `if`, so the five required checks still report), a failing
   cheap job stops the slow ones, a pnpm cache. **Merged** (#7, branch `ci/cache-skip-schedule`): the
   `changes` job skips `rust`, `perf` and `cargo-deny` on a change of only markdown or `docs/` (not
   `docs/error-codes.md`, which two crates compile in); caches are restored on every run and saved on `main`
   only; the daily scan is `.github/workflows/scan.yml`.
   Measured cold on the pull request: `rust` 7m35s (8m11s before), `perf` 5m41s (5m52s). Warm, on the `main` run
   after #9 against the cold run after #7: `perf` 357 s to 293 s; `rust` 481 s to 524 s, no gain: its time is a
   114 s step that frees runner disk plus a 315 s test step. Follow-up (CI-7): measure whether the disk step is
   still needed and what the test step rebuilds. Measured 2026-12-17: the runner now starts with about 85 GB free
   of 145 GB, so the removal runs only below 30 GB free (MR-16, #31; the rust job measured 369 s against
   423 to 453 s before); what the test step rebuilds stays open. CI-7 (2026-12-17): pnpm is installed by
   `npm ci` of `tools/pnpm`, so every tarball, the platform binary included, is checked against a hash in the
   repository (the `packageManager` hash covers only pnpm's small wrapper package); valgrind is pinned to
   noble's release version, since the bench gate's counts depend on it; `tools/check_repo.py` refuses pnpm
   installed by name and an apt package without a version. Left: what the test step rebuilds.
   The rust job's Postgres comes from a step with two registries (Google's Docker Hub mirror, then Docker Hub)
   since Docker Hub refused GitHub's runners on 2026-12-16 (branch `ci/postgres-two-registries`).
5. **Server, first group** (SV-1, SV-2, SV-3, SEC-1, SEC-2, SEC-3):
   SV-1 removes the per-record and per-field loops on the write path (one statement per model and field, one scope
   check per model) with 100-record and 100-child write cases in the round-trip test. **Merged** (#10,
   branch `feat/write-batch`; decisions 8 "Write budgets"): a create with 100 children sends what one with one
   child sends (an order with 100 lines 21 statements, 120 before; a contact with 100 people, each with an owner
   and two tags, 13, 411 before); a confirm of 100 orders 206, 305 before (2 per update op stay: follow-up, batch
   consecutive update ops of one model and field set, and check an action's references once per target model).
   Open: a schedule-page case for the scope refusal (the action path is tested, `hand_over` in `tests/actions.rs`;
   both call the same `Writer::check_scopes`). SV-2 turns the principal
   refresh into one joined statement with one in-flight refresh per token. SV-3 stops cloning the principal on
   every request (shared pointers built once). **SV-2 and SV-3 merged** (#15, bd405ca; branch
   `perf/principal-refresh`; decisions 7.1 "One refresh per token"): a cold signed-in request 1 statement and 1
   round trip (4 and 2 before), sign-in 7 statements (9), a due touch of a cached session the touch alone (4
   statements, 1 round trip; 8 and 5 before) keeping the cached principal; N concurrent cold requests of one
   session send one refresh; the principal and its role set are shared `Arc`s built once per read. SEC-1 stops a
   flood of random host names from reaching the control database, with SV-11 (the host cache's one lock):
   **merged** (#16, b55191c; branch `fix/tenant-host-cache`; decisions 7.1 "Host lookups"): 64 shards of CLOCK maps (one
   entry evicted, never the map cleared; a hit is one uncontended lock, no allocation), a per-network bucket of
   lookups of unknown hosts before any control statement (`ZN_UNKNOWN_HOSTS_PER_MINUTE` 60, `429 ZN-H428`; a
   found tenant gives its token back, a stale known host refreshes without one, the requests queued behind
   a lookup, and only those, share its answer, the start warms the known hosts within
   `ZN_TENANT_CACHE_WARM_MS`; bounds `ZN_TENANT_CACHE_KNOWN`, `ZN_TENANT_CACHE_UNKNOWN`,
   `ZN_UNKNOWN_HOSTS_NETWORKS`), and a `host` bench in the bench gate. Next after it: call
   `TenantCache::expire` (public, hidden from the docs until it has a caller) when a host is removed and
   when a tenant is held or suspended, so neither waits out the TTL (invalidation, decisions 12 "Caching").
   SEC-2 adds a short negative cache for unknown session tokens and a per-address limit on
   401s. **SEC-2 merged** (#18, 08995f3; branch `fix/unknown-token-limit`; decisions 7.1 "Unknown tokens"): a
   token the database did not know is refused from memory for `ZN_AUTH_UNKNOWN_TTL_MS` (3 s), bounded in
   bytes and per tenant; session lookups that find no session spend a per-network allowance
   (`ZN_AUTH_UNKNOWN_PER_MINUTE`, 60; the sign-in limiter's network levels), then `429 ZN-A533`. 200 random
   tokens from one network: 200 statements before, 60 now (140 refused with none); 50 requests of one dead
   token: 50 before, 1 now. A token a read found live skips the allowance for `ZN_AUTH_LIVE_TTL_MS` (the
   idle timeout), so an outsider on a shared address cannot refuse live sessions; the client address is the
   socket's. Both memories give a full global bound's room only from a tenant above its fair share, and a
   runner dropped mid-read spends nothing. Follow-ups: one shared network-bucket type for the sign-in limiter, this allowance and the
   unknown-host allowance; a trusted-proxy setting, so clients behind a proxy stop sharing its buckets (built: decisions 8 "Trusted proxies"). SEC-3 gives the listeners a header-read timeout, a connection cap and a per-tenant in-flight cap (this absorbs the earlier listener caps item, rule 18). **SEC-3 merged** (#35, 3bc2207; branch `fix/listener-limits`; decisions 8 "Listener limits"): both listeners run zn-server's own accept loop on hyper's HTTP/1 server connection (`listener.rs`) instead of `axum::serve`: connection slots (`ZN_MAX_CONNECTIONS` 4,096, `ZN_METRICS_MAX_CONNECTIONS` 16; at the cap the connection idle longest is asked to close for the new one, else accepting waits and the backlog holds the rest), a write timeout (`ZN_WRITE_TIMEOUT_MS` 30 s for a blocked write to move `ZN_WRITE_MIN_BYTES`, 16 KiB, since #92), head limits (`ZN_MAX_HEAD_BYTES` 64 KiB, `ZN_MAX_HEADERS` 100; then `431`), a shutdown grace (`ZN_SHUTDOWN_GRACE_MS` 15 s, the API listener's), a head timeout (`ZN_HEADER_READ_TIMEOUT_MS` 10 s from a connection's start or the first byte of its next head) and an idle keep-alive timeout (`ZN_IDLE_TIMEOUT_MS` 75 s) on hyper's header timer with a clock of our own; record requests in flight per tenant behind the auth layer (`ZN_IN_FLIGHT_PER_TENANT`, a quarter of the slots; above it `503 ZN-H441` with `Retry-After: 1`, `ZN-H442` when every slot is in use; a slot is held until its answer is written to the socket, so slow readers hold at most their tenant's share); metrics `zn_http_connections*` and pool `requests_in_flight`; bench `listener`. Follow-ups: a connection share per client network (needs PROXY protocol v2 behind a proxy: decisions 8 "Listener limits"); the idle wait starts only once an answer's tail is written (done, #91; decisions 8 "Writes"); a minimum transfer rate over a whole answer, body and tail (done, #92: `ZN_WRITE_MIN_BYTES`, rev91's P2; decisions 8 "Writes").
6. **Runtime, first group** (RT-1, RT-3, RT-2): RT-1 sizes the runtime cache from measured memory, not the worst
   case limit, with eviction counters (merged, #30, branch `perf/runtime-cache-by-memory`; row above); RT-3 builds a module runtime once per module version and not twice per
   first call (merged, #22, branch `perf/runtime-build-once`; row above); RT-2 makes the logic queue fair
   in run time, not only in queue places (merged, #44, branch `perf/logic-turns`; decisions 2.1 "Turns by
   run time": a queue per tenant on each engine thread, turns by start-time fair queueing on run time).
7. **SQL-5** (merged, #25, e3e1db3; branch `feat/index-every-path`): every declared filter, sort, rule and login
   path (`zn_engine::paths`) is covered by an index; the planner creates `(tenant_id, column, id)`
   (`__px`, `CONCURRENTLY`) for a filter nothing else covers and one index per default order with every
   term in its direction then `id` (`(tenant_id, ordered_at DESC NULLS LAST, number, id)`,
   `__ordered_at__0desc__number__px`; approved by the owner 2026-12-17), recorded in the install state so older databases get
   them on their next run (an unchanged target too), dropped first in expand when a field loses its
   bound, and `zn check` warns where it cannot (`ZN-E330` unbounded text, `ZN-E331` substring match;
   decisions 5 "Indexes for declared paths"). Review items of #25 done (desc, early drop, unchanged
   target, live EXPLAIN, populated and interrupted builds); `zn-sql/tests/plans.rs` proves a many-term
   order with a nullable first term reads its index with no sort, first page and deep in the null group.
   Second review done: the planner's index count is a tested budget (base 8, examples 6), a release an
   older framework left `expanding` finishes without path indexes instead of `ZN-M086`, the direction mark
   `0desc` cannot be a field name, and an order term only the author's index covers on an unbounded field
   is kept and warned (`ZN-E330`).
   Next after it: framework lengths for email, phone and url so they can be indexed; the compiler stops an
   order at a required single-column unique term, then the duplicate order indexes (currency `code`, role
   `key`, unit category `name`) are dropped in a contract; the nullable split scan and extended statistics
   with `order-index`.
8. **SDK, first group, beside the Rust work** (SDK-1, SDK-2, with T2): build many modules in one process (one
   probe, one parser) and in dependency order, so a module never reads a stale manifest of its dependency.
   **SDK-2 merged** (#9): `zn-build` takes many folders, evaluates them all,
   then writes them in dependency order (`buildMany`; `ZN-M120` a folder or module twice or a cycle, `ZN-M121` a
   dependency neither given nor built on the module path, both before anything is written; `ZN-M121` also refuses
   a single folder whose build would not read the dependency, deliberately); a dependency built in the run is read
   from its own folder before the module path, and a differing copy on the dependent's module path is `ZN-M120`;
   `pnpm build:modules` and `pnpm build:examples` are one process each, `zn build` takes many folders; no
   committed `dist/` changed. **SDK-1 merged** (#11, branch `perf/sdk-build-many`):
   one parser process reads a batch of folders (`readFolders`: at most 16 folders and 32 MB of source per batch,
   hints and answer size still per folder) and the startup probe runs beside the copies and their check; each
   folder keeps a sandbox of its own. The 5 examples: 25 processes on
   `main`, 17 with SDK-2, 9 with SDK-1; wall time 8.5 s, 6.2 s, 4.4 s (medians, numbers in the PR). Both follow-ups
   done in the T2 PR (branch `perf/sdk-build-skip`): a batch's folders are read only when the batch is sent (the
   parent holds one batch of sources at a time), and the batch bounds are the settings
   `ZN_BUILD_CHECK_BATCH_FOLDERS` / `ZN_BUILD_CHECK_BATCH_BYTES` (`ZN-M122`).
9. **R4: the per-request compile of filters, order and access rules.** Measure it first with benches in the bench
   gate; only if it is a real share of a request, compile per model and role set into a cached template. No cache
   on a guess.
10. **T2: skip modules whose sources are unchanged and build independent modules in parallel**, keeping
    `pnpm build:modules --frozen` exact (a skipped module is still proven equal to its committed `dist/`).
    **Merged** (#17, 93a2ec7; branch `perf/sdk-build-skip`; decisions 4 "Build cache and parallel sandboxes"): up to
    `ZN_BUILD_SANDBOXES` sandboxes at once (`inTurn`, first failure in order wins); a module whose inputs (folder,
    SDK and its `spec/` schemas, Node, TypeScript, limits, the manifests and lockfiles of what it reads) and
    outputs match its stamp is reused and printed `unchanged`; stamps live in `ZN_BUILD_CACHE` outside the
    repository, a folder per stamp format, pruned only where a `CACHEDIR.TAG` marks it as ours, and a folder
    another user could write to is not used; CI sets the cache `off`, so it always builds and proves the bytes;
    `--rebuild`; `ZN-M122` (settings), `ZN-M123` (cache warning); `zn build` passes the `ZN_BUILD_*` settings
    and `XDG_CACHE_HOME` through; sandboxes default to the processors, at most 4. Review rev17 fixed in the PR.
11. **C1: source file and line in the manifest**, so check, install and API errors say `models/order.ts:42`. A
    contract change, made alone, after R2 and T1.
12. **Second and third groups by lane** (smaller or later findings from the 2026-12-14 review: formula evaluation
    speed, smaller logic bundles, prepared statements for fixed write statements, one date grammar, purity checks
    on a real syntax tree, job and input loading statements, redacting `Debug` on lease types, the docs pointer
    cleanup, gates for SQL built outside `zn-sql` and for secret-shaped strings, and the P3 list).
    **CI-5, gates for rules 7 and 11: merged** (#27, 142e493, branch `ci/rule7-rule11-gates`; decisions 9 "Gates for rules 7
    and 11"): `check_sql_text` in `tools/check_repo.py` and a secret scan in `tools/guard.sh` (CLAUDE.md
    "Gates"). `main` is clean for both: every SQL literal outside `zn-sql` is test code, every credential URL
    a placeholder. The first review's should-fix items are in (SQL pieces built at run time, `.sql` files and
    `include_str!` of one, one Rust tokenizer, Anthropic and OpenAI keys), each with a self-test.
    **SDK-3, formula evaluation speed: merged** (#20, d81a3f5; branch `perf/formula-compile-once`; decisions 2.1 "Formulas
    compiled once"): the bundle compiles each formula once into closures that keep values parsed between nodes
    and format only the result (`@znova/sdk/decimal` gains `parseDecimal`, `formatDecimal` and the `*Parsed`
    twins); results unchanged on every vector. 10,000 rows in Node: a product about 13.7 to 9.3 ms, a 5-line
    sum 31.5 to 28.3 ms, a nested formula 62.4 to 26.2 ms (`packages/sdk/test/formula.bench.ts`). Checked
    against an oracle copy of the old text library (`packages/sdk/test/fixtures/decimal-text-oracle.ts`). Not
    measured in QuickJS yet: item 16.
    **Glue guard (found in the #20 review): merged** (#23, da7bcf8; branch `fix/sdk-glue-guard`; decisions 4 "The glue's names
    are the bundle's own"): module files may name nothing starting with `__zn` (`ZN-M135`, the syntax-tree walk of
    `shadow-parse.ts`), and the glue's `__znS` is frozen all the way down as it is made (`records.ts` `frozen`,
    with `Object.freeze` captured before module code runs); bundles rebuilt. The same PR takes the #17 review's
    build cache nits: the stamp folder is tagged whenever its `CACHEDIR.TAG` is missing (`wx`), both cache
    folders are looked at again after `mkdir`, stamps are opened with `O_NOFOLLOW | O_NONBLOCK` and checked on
    the open file (pruning too, so a FIFO never blocks a build), and a missing `spec/` is a clear error.
    Review rev23 taken (decisions 4 "Module code cannot replace what the bundle's libraries call"): module files
    may not bind a global of the logic runtime, or assign one by name (`ZN-M136`, the list in
    `packages/sdk/src/runtime-globals.json`, held equal to `zn_runtime::GLOBALS` by a zn-runtime test);
    `records.ts` and `decimal.ts` call only built-ins captured when they load (a module patching
    `WeakMap.prototype.get` or `Object.hasOwn` changes no formula result); the glue's data is JSON text parsed by
    `frozenJson`; the cache tag is read like a stamp, only its signature, and a bad tag prunes nothing with one
    warning; temporary stamps are created with `wx`. Review rev23c taken: the record classes walk shapes by
    index (array destructuring called the realm's iterator, which could rename a field of a cached row class),
    descriptors have no prototype, and the error constructors, `String`, `Number` and `Proxy` are captured too;
    a module patching the array iterator changes no formula result. Follow-up (Next item 18, P1): freeze the
    realm's built-ins in zn-runtime before module code is evaluated, which closes what the captures leave open
    (values and index setters placed on `Object.prototype` or `Array.prototype`).
13. **Design notes the owner reads before anything is built:** D1 native column-wise decimal functions for the
    sandbox (decide after T1 shows what authors still write as `get`), still open; D2 built-in Rust features for
    heavy set-based work such as stock reservation, waiting for the Inventory app. D3 and D4 are decided (owner,
    2026-12-15, recommended answers; contract PR #14) and move to items 14 and 15.
14. **D3: external calls in a business flow** (decided; decisions 2.3 "External calls in a business flow" and 4
    "Call definitions"; codes `ZN-G870`-`G879`, `ZN-E310`-`E319` (`E310`-`E314` assigned by the contract),
    `ZN-M140`-`M144` (`M140` assigned), `ZN-J722`-`J729` (`J722`-`J725` assigned)). Build order:
    (1) the contract, PR #14; (2) one `Egress` in the server from `ZN_EGRESS_*` settings, with the shares wired;
    (3) gates G1 (egress refuses a call inside an open transaction; jobs join a `zn_obs` scope first) and G3 (the
    check_repo allowlist of crates and files that may use `zn_egress`, which must list zn-secret's `attach.rs`
    and zn-server's `metrics.rs`); (4) the `zn.call` and `zn.call_as` kinds
    (role-carrying framework kinds, `Handlers::with_role_effect`), the `zn_call` table, the `for_user` column
    (framework migration `jobs-0003-call-user`, `Check::NullUnless`) with `Ctx::role_run_for`, the claim's role
    check, the paged halving write-back (`Finish::Page(pages)`, the page's statement bound) and the
    `EffectHandler::buried` hook (only `queued` units end `failed`; `sending` ones go to `zn.call_settle`, then
    `unknown`; the effect bury in its own bounded transaction; `ZN-J724`, `ZN-J725`), with the budget
    test for 1 and 100 units, G2, the unknown-outcome tests and `Finish::Retry(floor)` in zn-jobs; (5) the server applies
    the `call` op with its host checks, the pinned values and the write-back guard, after C4d so the enqueue
    rides in the action's wave; (6) `auth` once tenant secrets, bound to their origins, land.
    The egress half of the secrets is built (zn-secret slice 2, decisions 7.6 "As built, slice 2"): in (4) the
    `zn.call` claim's first wave carries `zn_secret::attach::fetch` for the distinct secret names of its units
    (budget: +1 statement, +0 round trips, the same for 1 and 100 units), reads it with `Batch::read`, and the
    perform builds `zn_egress::HeaderValue::secret(batch.attach(name, use)?, template)`; egress does the rest
    (origin check per hop, uses, open, `ZN-G870`-`G876`). Gate G1 takes `ZN-G877`-`G879`.
15. **D4: the OpenAPI document** (decided; decisions 7.1 "The OpenAPI document"; codes `ZN-H474`-`H479`). Build
    order: (1) the prerequisites: one `Compiler::readable_fields(model, roles)` used by every channel, and read
    and search leaving out a `ref_many` or `children` field into an unreadable model; (2) the generator (the
    `surface` module in zn-engine, the rendering in zn-server), `GET /api/v1/openapi.json` with `?module=`
    slices, its cache, single flight and build slots, the `ZN_OPENAPI_*` settings, `zn openapi` in the CLI, the
    golden documents under `spec/openapi/`, the round-trip budget and the bench.
16. **Formula bench in QuickJS** (follow-up of SDK-3, decisions 2.1 "Formulas compiled once"): the Node numbers
    do not cover the sandbox, where bundles run, and no bench of the gate covers formulas. Add a zn-runtime
    `[[bench]]` (`harness = false`, iterations as its argument) that loads a built bundle with formula computes
    (`spec/examples/sales/dist`, or a small bench module with the three formulas of `formula.bench.ts`) and per
    iteration runs one formula compute over a fixed batch of rows through the runtime; its baseline goes into
    `tools/bench-baselines.json` so `tools/bench.py check` (the CI perf job) gates instructions and heap blocks.
17. **P1 of the measured review of 2026-12-16** (System reviews below; numbers from a scratch database with one
    tenant of 2 million order lines, debug build on two cores):
    - Reads at scale: no index served a model's default order, so a 50-row list page took 0.6 to 3 s and one cold
      read reached the 8 s range timeout (503). One index per declared order, every term with its direction and
      nulls position, then `id`, measured 806 to 6 ms: folded into SQL-5 (#25). Then: cut the page of ids before
      joining display names and children (`zn-sql` render read; the lines subquery ran 80k times for 50 rows;
      merged, #43, branch `perf/read-page-first`, decisions 3 "The page first": 7.8 s to 0.27 s), and
      `jit = off` in the lanes' startup options (JIT took 0.7 to 0.9 s of a 3 s read; merged, #29, branch
      `perf/sql-jit-off`, read back with the five bounds).
    - Actions per record (rule 17): an action over 100 records sends 205 to 406 statements (`zn-server` records
      ops, update and delete one by one); batch updates and deletes to a fixed count and add delete budgets to
      decisions "Write budgets".
    - Runtime: RT-1 measured (a runtime uses 105 to 378 KB but the cache reserves 64 MiB each, so 100 tenants in
      turn rebuild on every call; fixed by the RT-1 pull request: 0.10 builds a call over 10 rounds) and RT-2 measured (a queued call of a quiet tenant expired behind a busy one).
    - Jobs: one lease statement for plain and effect kinds (the two pipelined leases cost an extra round trip
      under load; the flaky `budget` test; MR-5 merged (#51, 5c27137), see its row
      above: an idle visit 9 statements in 6 round trips, a job 5 in 3), and find due tenants from the oldest due jobs instead of walking
      tenants with only future jobs (100k such tenants: about 10 polls before a due job is found).
    - Install: a time budget for the whole recompute page (a page held 2000 row locks 1.55 s against the 2 s
      request lock wait). **MR-7 merged** (#33; branch `perf/recompute-page-budget`; decisions 5 "Page
      budget"): `ZN_INSTALL_PAGE_BUDGET_MS` (500 ms or a quarter of `ZN_DB_LOCK_TIMEOUT_MS`, 1 to 60,000,
      `ZN-M145`, `zn migrate --page-budget-ms`); a page holding its rows past it commits and halves the next
      pages, four calm pages double them back under the compute limits' ceiling, and each statement of a page
      of more than one row stops at the page lock wait plus the budget (below `ZN_DB_LOCK_TIMEOUT_MS`; a cancel
      halves, a page of one row runs unbounded); proved with a scripted clock (feature `test-clock`) in
      `crates/zn-install/tests/budget.rs`.
    - Listeners: SEC-3 (header-read timeout, connection caps, per-tenant in-flight share), merged (#35, branch
      `fix/listener-limits`; item 5).
18. **P1: freeze the logic realm's intrinsics** (#23, reviews rev23 and rev23c; decisions 4 "Module code cannot
    replace what the bundle's libraries call"). Until zn-runtime freezes the realm's built-ins (the prototypes
    of `Object`, `Array`, `Function`, the iterators, the error and collection constructors, every global) after
    the SDK libraries load and before a bundle's module code is evaluated, as the build sandbox's `sealGlobals`
    does, a module can forge its own formula results: a value on `Object.prototype` answers a read of a column
    the batch's `cols` or `valid` leaves out, and an `Array.prototype` index setter runs for every push and
    `values[i] =` of a result column (rev23c made a total `999.00`), and a `toJSON` on a prototype runs when the
    host turns a write set or violations into JSON (`from_js.rs`), after the glue's checks. The lead builds it as
    its own PR; then the SDK's captures become a second line, and a test patches each residue above and expects
    the result unchanged.
    - Merged (#34, 954dc3f; branch `fix/sdk-glue-intrinsics`): every glue path (actions and write sets, mail options,
      checks, batch checks, computes, suggestions, `runtime.ts`), not only formulas, calls only built-ins
      captured at load and walks lists by index; a record's frame, row, recorder, writes and related records
      are private class fields and records are frozen (a draft's `r` was the write set, and a model field
      named `f`, `i`, `r` or `o` broke every record class of its model); `packages/sdk/test/intrinsics.test.ts` runs each path under 47 patches, one at a
      time. What is left is the three residues above (decisions 4).
    - Merged (#39, 7ac332e; branch `fix/realm-freeze`; decisions 2.1 "The realm is frozen before the
      bundle"): every runtime freezes the realm before the bundle loads (`zn-runtime` `quickjs/realm.js`), each
      residue above (the `toJSON` one included) patched from module code is refused and the formulas and write
      sets answer unchanged (`tests/conformance/realm.rs`); the freeze costs about 2.5 ms and 150 KiB per
      runtime built, nothing per call but a dearer memory measure (bench `pool_call` baseline 25,829
      instructions and 8 blocks; bench `instantiate` gates the runtime build itself).
    - Record member names: done (#38; decisions 4 "Names", "Record member names"). A model field named
      `set` made every draft class of its model throw ("Cannot redefine property: set"), so every action on
      the model failed. Field names of models and extensions may
      not be `set` or `constructor` (the members records and drafts have besides fields and system columns):
      the SDK refuses them at authoring (`ZN-M146`, `RECORD_MEMBERS` in `model.ts`), `zn check` reports them
      as `ZN-E122`; action arguments may use them. A test walks the row and draft prototypes and fails on a
      member the reserved lists leave out. A created record is known to the glue through a weak map bound
      to its run, never by its own `model`/`tmp` keys.
    - Field name rules on both sides: merged (#40, 0d8d35a; branch `fix/sdk-pg-system-columns`; decisions 4
      "Names"). The SDK now also refuses the hidden Postgres columns, names over 63 bytes and an `_id`/`_ids`
      suffix at authoring, for fields and action arguments, as `zn check` does; a zn-engine test keeps the
      lists and the length equal.
19. **P1 of the code review of 2026-12-17** (System reviews below; every item checked in the code by the lead).
    - Logic input reads unbounded (RT-5; branch `fix/logic-input-budget`, pull request #53; decisions 2.1
      "Input budget"): every logic load (`zn_logic::Loader`) now reads under one `zn_sql::ReadBudget` of the
      runtime's input limit, each row counted as it decodes at the bytes it adds to the batch and the read
      stopped at the row past it (`Tx::select_within`), the rows charged to the answer memory; over is
      `ZN-L612 logic.input_budget` (the engine's own check too), `503 ZN-H423` on a request, and a recompute
      page halves on it like `ZN-L602`, a page of one row holding its tenant at once (`ZN-M130`). After the
      review of #53: a page whose answer memory refuses the load (`ZN-S335`) halves the same way; shipped
      records over the limit hold their tenant (`ZN-M089`); the limit is the operator setting
      `ZN_LOGIC_INPUT_BYTES` (32 MiB, 64 KiB to 64 MiB, `ZN-L613`); a caller's scope rides in the relation's
      own statement, so hidden rows are never read and the second statement that filtered them is gone.
      Tests: `zn-sql/tests/bounded.rs`, `zn-install/tests/input.rs`, `zn-server/tests/load.rs`, the
      action test in `zn-server/tests/actions.rs`.
    - The migration lock is polled forever (`zn-sql` control migrator `lock`), against decisions 5 "never waiting
      without a timeout": a stuck holder hangs the server start, `zn tenant create` and `zn migrate`. Fixed in
      #52 (branch `fix/migration-lock-wait`): `ZN_MIGRATION_LOCK_WAIT_MS` (`zn_sql::control::LockWait`,
      10 minutes, 1 s to 24 h, `ZN-S396`; `zn migrate --lock-wait-ms`), `ZN-S395` past it, jittered polling, a
      log line while waiting; live test in `crates/zn-sql/tests/migrator.rs`.
    - Sort terms (merged #48, e30b230; decisions 3 "Sort terms"): the compiler drops a
      field's later terms and stops at `id` (every term still checked), `zn_sql::keyset` is nested and linear in
      the terms (200 terms: 399 parameters, was 20,100; same plans and pages), and `ZN_ORDER_TERMS` (32) bounds
      `order` and `ZN_GROUP_TERMS` (8, was a fixed 8) `group_by` and `measures`, refused with `400 ZN-H412`.
      Then the row comparison (SQL-13, merged #118, below): one index condition for an order
      of one direction without nulls.
    - Action ops one record at a time (MR-4; item 17's second bullet): waits for the owner (Waiting on the owner).
    - The serving process holds the database owner's URL (`ZN_ADMIN_DATABASE_URL`) for its whole life, so a
      sandbox escape would reach owner rights (FORCE RLS off). Fixed (merged #56; decisions 5 "Migrations run outside server startup"): by default (`ZN_MIGRATE_ON_START=off`) the
      server needs no owner URL and never migrates; it reads the installed schema version in one statement on
      the control role (framework migration `server-0002-control-reads` grants the reads) and serves a schema
      it can run against, else listens not ready (`503 ZN-H495`) and checks again with backoff
      (`ZN_SCHEMA_CHECK_MAX_MS`) until `zn migrate` ran, and while a run holds the migration lock (the same
      statement reads `pg_locks`); an owner URL with `off` refuses the start (`ZN-H503`).
      `ZN_MIGRATE_ON_START=on` (development) migrates at start, refused beside another instance (`ZN-H496`,
      connections named `znova-server`, the lock kept until its own connections are open), and drops the
      URL and every owner connection before serving. `zn migrate`, `zn plan`, `zn tenant create|release`
      need the owner URL (`ZN-C720`). The first `zn migrate` after it moves every tenant's data half once
      (zn-install's `lib.rs` is in the sync key).
    - Follow-up of #56: `zn_install::fit` serves an older binary against any newer installed versions, wider
      than N-1 (it copies the executor's rule, `apply.rs` `serves_as_is`); bound both to N-1 together.
    - Follow-up of #56: a start read holds one tenant transaction per tenant without a finished run: fixed with
      the hold refresh (`fix/holds-refresh`, pull request #60): the start reads them in one statement through `zn_held_tenants`
      (decisions 7.1 "Held tenants listed across tenants").
    - The status rows of merged work said "pull request open": brought up to date in the review's docs pull
      request; every merge updates its row from now on.
    - CI cancelled runs on `main` when a newer merge came: fixed in the CI pull request of the review (with the
      guard failing closed, the status rule and a workflow safety gate in CI, a stricter `.vue` and secret check
      and a harder Bash hook).
    Next after these (P2, ranked in the review): the shipped-data copy cap at build (PR #54, `data/` and `demo/` out of the copy, the
    copy, time, heap and result limits are `ZN_BUILD_*` settings), the
    authoring taint check still a token scan (`ZN-M051`, two bypasses; built: SDK-5, item 21), the readiness route without a rate limit
    or slot, the zone lookup without single flight, a role run binding every company id (built: item 23), an audit record for
    password and session admin actions, the tenant cache never expired on a suspend, redacted `Debug` for tokens,
    hashes and payloads with a gate, and the trusted-proxy setting (built: decisions 8 "Trusted proxies").
20. **SDK-12: base module gaps** (lead, 2026-12-17; pull request #50, branch `fix/base-gaps`; base 0.2.0).
    Three of four closed in the module: logins stored in the sign-in form, so `login_unique` refuses a case
    variant at the write (decisions 7.1 "Logins in the sign-in form"); at most one base unit per unit category
    (`base`, the computed `base_of`, set only at factor 1, and its unique index; decisions 4 "Base units"); a
    user reads their own record (rule `themselves`, decisions 7.1 "Users read themselves"). The fourth, a
    company never its own ancestor, needs a framework check form (decisions 4 "A company is never its own
    ancestor": a recursive check per write set); queued for a Rust builder with the contract change first.
    `zn tenant create` and `zn tenant token` normalise `--admin` the same way; the token finds the user through
    the credential first. The upgrade from 0.1.0 with data, a held tenant (`ZN-M160`, new: the database refusing
    computed values now holds the tenant instead of stopping the run) and its release after the fix are proven
    by `crates/zn-install/tests/base_upgrade.rs` (decisions 4 "Base 0.1.0 to 0.2.0 on an existing tenant",
    section 5 "Shipped data"); the login check against sign-in over every scalar by
    `crates/zn-cli/tests/login_forms.rs`. Review rev50's items are all in. Follow-ups: `zn check` now refuses a
    `where` check as the planner does (`ZN-E335`, SDK-13, done); `base_of` gets both
    the reference index and `base_unique` on `(tenant_id, base_of)` (zn-schema `field.rs`), so zn-schema should
    skip the reference index when a unique constraint leads with that column.
21. **P1 of the measured review of 2026-12-18** (System reviews below; the top items checked in the code by the
    lead). In order:
    - Holds are read only at start: fixed (branch `fix/holds-refresh`, pull request #60; decisions 7.1 "Held
      tenants listed across tenants"). A serving process reads the held tenants again every `ZN_HOLDS_REFRESH_MS`
      (5 s, jittered, `ZN-H504`) in one statement through the reviewed definer `zn_held_tenants` (tenant ids
      only; migration `sql-0004-held-tenants`), swapped with `AppState::replace_holds`, so the HTTP layer and
      the job worker see a hold made or removed by `zn migrate` without a restart; a failed refresh keeps the
      last view (`ZN-H505`), and a failing view older than 12 intervals takes readiness down until a refresh
      succeeds; metrics `zn_holds_refreshes_total`, `zn_holds_refresh_failing`, `zn_holds_age_seconds`. The
      start's across role check tolerates a definer a newer release added (an older binary beside a newer
      schema, logged). Tests: `crates/zn-server/tests/holds.rs`, `crates/zn-server/tests/startup.rs`,
      `crates/zn-sql/tests/across.rs`.
    - `Debug` of secrets: done (#62, abd29e4; decisions 7.5). `Credential`, `NewSession`
      (zn-auth), `Enqueue`, `Leased` (zn-sql) and `Job`/`NewJob` (zn-jobs) write `Debug` by hand without the
      secret, each with a canary test; `check_repo` fails a derived `Debug` over a secret-named field
      (`DEBUG_SECRET_ALLOWED` lists the nine look-alikes with reasons).
    - `ZN-M051` as an AST allowlist (SDK-5, owner allowed 2026-12-19; pull request #119, in
      review): `packages/sdk/src/purity.ts` reads every compute on the syntax tree of the ZN-M092 parse (same
      parser process, no second parse) before any module code runs, follows every name it reaches through the
      file's helpers and the lib files it imports, and refuses what it cannot prove (`ZN-M051`, `ZN-M170` to
      `ZN-M173`); the three holes (a `computes` object in a variable, a destructured binding, `globalThis[...]`)
      and a fourth (a name another file declares, reached without an import through the bundle's shared scope)
      are refused. The review of #119 found four more classes (a parameter default reading the outer name, a
      `var` another file declares again, a function used other than by a call, a definition or entry that is
      not plain data); each is closed by narrowing the grammar (decisions 4 "Compute purity is proven on the
      syntax tree"), and a bundled file Node strips but the parser rejects is refused (`ZN-M173`). The bundle
      runtime refuses a definition, section or entry that is not plain data and freezes them, so no file
      swaps a compute after `model()` (dists rebuilt). The third review found two more classes (a binding an
      import leads to skipped the binding rules; SDK values were frozen only on the surface, so a model file
      or an action could store on `today().plus` or on a record's base class): every binding reached is now
      admitted by one rule, re-exports followed, and `harden.ts` freezes every graph the SDK hands to module
      code all the way down, bound once per bundle (decisions 4 "Compute purity is proven on the syntax
      tree"). The fourth review found a generator bypass (a generator's result inherits from the function's
      own open `prototype`): a followed function must now be of a listed kind, plain or async, and every
      generator is ZN-M172; definitions get the brand checks on every object, and SDK imports are listed in
      the check. The token scan `findServerUse` is gone. Tests: `packages/sdk/test/purity.test.ts`.
    - Keyset as a row comparison when every term sorts one way and none is nullable (SQL-13; allowed by the
      owner 2026-12-19): done, merged (#118; decisions 3 "Continuations").
      The query model's `Cond::Row` (rendered only in zn-sql, an empty row `ZN-S302`), used by
      `zn_sql::keyset`; mixed directions or a nullable term keep the nested form. Measured, a page of 7 deep
      in its leading group: 204 index buffers to 4 on 200,000 rows, 441 to 4 on 1,000,000; statement counts
      unchanged. Since SQL-14 (item 26) the compiler appends `id` descending after an all-descending order,
      so a descending order of never-null terms gets the row form without `id` sent. The server path emitting the row form is proven
      (`answers.rs`, statement text from `pg_stat_statements`; the required-column guarantee is in decisions).
    - The tenant cache is never expired on a suspend or a removed host: fixed (#66, 4ba6e72;
      decisions 7.1 "Host changes"). Triggers on `zn_tenant` (a status change) and `zn_tenant_host` (a host
      added, removed or moved) write the control table `zn_tenant_change` (migration
      `server-0003-tenant-changes`, R0, a new `DdlOp::Trigger` and trigger functions in zn-sql); a serving
      process reads it every `ZN_TENANT_REFRESH_MS` (2 s, jittered, `ZN-H506`) in one statement on the control
      connection, after a `pg_snapshot` mark, so every committed change is read exactly once whatever the
      commit order, and expires only the hosts it names (nothing changed: one statement, nothing expired). A
      lookup in flight across an expiry keeps no fresh answer (an epoch). A failed read keeps the cache and
      the mark (`ZN-H507`); the TTL stays the bound. The triggers only insert; the first page of each read
      deletes at most 1,000 rows past twice the longest TTL, `SKIP LOCKED`, in the same statement, so no
      writer waits on retention; a read longer than one deadline goes on from its last page at the next
      refresh; an index on `zn_tenant_host (tenant_id)` serves the trigger (review of #66). Metrics
      `zn_tenants_host_change_reads_total`, `zn_tenants_host_change_failing`, `zn_tenants_host_changed_total`,
      `zn_tenants_host_changes_pruned_total`. Also rev60's NITs on #60: the
      startup test builds its lists from `migrate::lists`, a hold without a code prints no empty code, and
      every definer tolerated for a newer release is logged. Tests: `crates/zn-server/tests/tenant_changes.rs`,
      `crates/zn-sql/tests/host_changes.rs`.
    P2 (measured or checked in code):
    - filter limits as settings: done (`ZN_FILTER_NODES`, `ZN_FILTER_LIST_VALUES`, `ZN_FILTER_VALUES`);
    - the trusted-proxy walk bench (decisions 8 "Trusted proxies": a baseline measured under valgrind
      first, never seeded by CI);
    - the operations guide `docs/guide/operations.md`: written for what is built (roles and migrations,
      the master key file and its backup, core dumps off, encrypted swap, trusted proxies, the operator
      listener, shutdown, raising limits); the partition maintenance schedule (`zn maintain`) lands with
      the time partitions pull request and audit anchor shipping with AUDIT-1, each in its own change;
      `check_repo` fails on a `ZN_*` name in a guide that CLAUDE.md does not name (`check_guide_settings`);
    - three reads without a limit that grow with data (`principal.rs` company list, `records/read.rs` exact
      scope, `records/apply.rs`), and a renderer that requires a limit or a stated reason;
    - the request-key meter read by metrics, and the gate matching it (done: per route, exported, and the
      gate reads a return type holding a `Stat` type, #103);
    - rule 20: sandbox run and queue-wait time, job outcome counters and lag;
    - the readiness route's protection: still open, now P1 of the code review of 2026-12-18b (Next item 22: one
      cached verdict for every probe, generic public bodies). Done separately: the trusted-proxy setting
      (`ZN_TRUSTED_PROXIES`, #69, decisions 8 "Trusted proxies"; PROXY protocol v2 and `Forwarded` left for when a
      deployment needs them);
    - an audit table for password, session and user or role writes: designed in decisions 7.7 (hash-chained
      per tenant, monthly partitions, anchors from `zn maintain`); slice 1 time partitions and `zn maintain`,
      slice 2 the audit log; slice 1 merged (#71, 7996e7d; the flaky headroom test fixed in #76, 02e9bb5) (zn-sql
      `partition` and `Migrator::partitions`, every install run, `zn maintain`, the server's headroom read and
      degraded readiness; tests in zn-sql, zn-install, zn-cli and zn-server `tests/partitions.rs` and
      `tests/maintain.rs`; the rev71 fixes: months ahead first and failures per step, the partition mark,
      the parent index's short lock wait and no expiry after a failed index step, `ZN_PARTITION_STATEMENT_MS`, the
      no-op run in 4 statements and 2 round trips, install failing only on a missing
      month, the operations guide's "Partition maintenance"); slice 2 (AUDIT-1) next, after the P1 fixes of Next item 22;
    - SDK-4: comments blanked in library text (measured: base `logic.js` 93,712 B, minus 25.6 % raw and 36 %
      gzip);
    - `build.test.ts` split by feature (most of the TypeScript test time);
    - CI: test binaries in parallel (285 s of the rust job runs them one after another). Done: the scan also
      runs on every push to `main` (the schedule ran every one to two days), and the rust and perf jobs time
      out at 20 and 25 minutes (were 30);
    - a per-compute source hash, so a logic change recomputes only what changed;
    - job visits run side by side;
    - shipped records and the write path's `existing` reads batched (measured by each pull request's budget);
    - zn-secret (stored secrets for credentials and AI provider keys; decisions 7.6), in three slices. Slice 1
      merged (#68, 1adeb79): the `zn-secret` crate (key file `ZN_KEY_FILE` with
      `ZN_KEY_VERSION`, AES-256-GCM-SIV through aws-lc-rs, the labelled binding, canonical origins and uses,
      the `Wrapper` trait with the key file as its one implementation), migration `sql-0005-secrets`
      (`zn_tenant_key`, `zn_secret`, the control table `zn_secret_check`), set, list, delete and the batch
      fetch in `zn_sql::secret`, the start's key check (`Keys` in `AppState`), `zn secret keygen|set|list|delete`, `ZN-G840`-`G863`;
      proven live in zn-secret's `tests/store.rs`, zn-server's `tests/secrets.rs` and zn-cli's `tests/secret.rs`;
      the choices made while building it are in decisions 7.6 "As built, slice 1".
      Slice 2, egress half: merged (#74, 26d84c1): `HeaderValue::secret` in zn-egress (a
      stored secret in a template, opened per hop right before the connection, once the hop holds its slots, refused off its bound origins
      `ZN-G870` and on a redirect off them `ZN-G871`, a downgrade to http included, a redirect to another bound
      origin keeps it; the open's refusals `ZN-G872` uses, `ZN-G873` no key, `ZN-G874` seal, `ZN-G875` template,
      `ZN-G876` value; `EgressStats::secrets`), `zn_secret::attach` (the claim's fetch and `Batch`/`Attached`,
      the `Secret` implementation), the metrics `zn_secret_opens_total`, `zn_secret_refusals_total{reason}` and
      the gauge `zn_secret_key{state}`, the test of two first sets for a new tenant and of a lost first-key race
      (rev68); the `zn.call` handler wires it in with D3 (Next item 14). Admin half after AUDIT-1: the general audit
      table (AUDIT-1, decisions 7.7 slice 2) with an audit record per set and delete, the dedicated right to manage secrets
      and the admin endpoints with their rate limit. Slice 3: master key rotation (accepted second key,
      `zn maintain` rewrap, phase (c) refused while rows remain) and data key rotation;
    - `tenant_activity` deleted (no caller); a field indexed and unique gets one index. Done: install refuses a
      symbolic link or special file in `data/` and `demo/` (`ZN-M076`; the old reader followed a link to a file outside
      the module and loaded it, proven by `tests/shipped.rs`; since #54 the build no longer copies those
      folders, so nothing else caught it). `shipped.rs` is in the sync key, so the next `zn migrate` moves
      every tenant's data half once.

22. **P1 of the code review of 2026-12-18b** (System reviews below; every item checked in the code by the lead
    on 2026-12-18). No reviewer ranked a finding P1; the lead did, for security and availability:
    - `zn_tenant_key` was a plain table, so the application role could update and delete every tenant's
      wrapped data key. Fixed in pull request #80 (branch `fix/secret-p1`; decisions 7.6 "As built, P1
      fixes"): migration `sql-0006-secret-keys-append-only` (R0, `DdlOp::AppendOnly`); `zn_secret` keeps
      `UPDATE` and `DELETE` (an upsert, a delete, rotation re-seals), recorded why. Tests: zn-secret
      `tests/store.rs` (rights as `zn_app`, the upgrade from `sql-0005` with data run twice), zn-server
      `tests/secrets.rs`.
    - The first `zn secret` command run with any key file inserted that key's check value. Fixed in #80:
      the commands verify only (`Keys::start_verified`, `Control::stored_secret_check`, one read-only
      statement), none stored is `ZN-G864`, only the server start stores it. Tests: zn-secret
      `tests/store.rs`, zn-cli `tests/secret.rs`.
    - The start's isolation check named the control tables by hand. Fixed in #80 (decisions 7.1 "The
      isolation list follows the migrations"): `zn_sql::control::CONTROL_RELATIONS`, passed to the statement
      as a parameter and compared by tests with every control relation the migrations create (zn-sql
      `control/isolation.rs`, zn-server `migrate.rs` over `migrate::lists`); live in zn-sql
      `tests/control.rs`.
    - rights1 (from the review of #80): append-only tables were append-only only by the migrations'
      revokes, so a later broad grant gave the application or control role `UPDATE` or `DELETE` back
      unnoticed. Branch `fix/append-only-rights`, merged (#124; decisions 7.1 "Append-only tables stay
      append-only"): the start and every command checking the request pool or opening the control connection
      (`zn migrate`, `zn secret set|list|delete`, `zn tenant create|token|release`) refuse
      a role that, itself, through a member role or `PUBLIC`, may `UPDATE`, `DELETE` or `TRUNCATE` a table
      append-only for it (`ZN-H521`), read in the role statement each check already sends (no statement
      added, counted in zn-server `tests/startup.rs`); one list, `zn_sql::append_only::APPEND_ONLY`, tied to
      every `DdlOp::AppendOnly` both ways (zn-sql `append_only/tests.rs`, zn-server `migrate.rs`); live in
      zn-server `tests/startup.rs` for both roles. Also `TRUNCATE` on any table under the tenant policy for
      the pool's role (row-level security does not filter it), refused with `ZN-H522` from the same
      statement, live in the same file. A gate came with it (decisions 7.6 "The `zn secret` commands never
      store the key check"): `tools/check_repo.py` `check_key_check_store` allows `Keys::checked` only in
      `crates/zn-server/src/lib.rs` outside test code.
    - R-rights2 (from the review of #124): a role holding `TRIGGER` on a table can attach a trigger whose
      function it makes in its own `pg_temp`; checked live, the trigger runs in other sessions' statements
      with their rights (a superuser's `INSERT` made the role a superuser). Branch `fix/role-trigger-rights`,
      done, merged (#130; decisions 7.1 "No trigger right on any table"): both role reads refuse `TRIGGER` on
      any table, partition or view outside the system schemas (`ZN-H523`), one more subquery in the same
      statement (still one statement, measured 9 ms over 10,000 tables); a start that waited for
      `zn migrate` judges the control role again once the schema fits (one statement on that path only);
      live tests for `TRIGGER` each way, `TRUNCATE` on a partition alone (`ZN-H522`), `pg_write_all_data`
      membership (`ZN-H521`) and that no append-only table is partitioned; `ZN-H521` to `ZN-H523` and
      `ZN-H434` documented for every command that raises them. Folded in from the measured review of
      2026-12-20 (mr4-sec): `MAINTAIN` (a `LOCK` in `ACCESS EXCLUSIVE` mode, also through `pg_maintain`)
      now counts in `ZN-H434` (control tables), `ZN-H521` (append-only tables) and `ZN-H522` (tenant
      tables), live for the grant and the membership (on tenant tables as defence in depth: `UPDATE` may
      already lock them); `ZN-H434` reads memberships with `MEMBER`, no longer `SET` (measured by mr4-srv:
      an `ADMIN`-only membership passed, then granted itself `SET` and read every tenant), live with that
      sequence in zn-sql `tests/control.rs`; `control/role.rs` listed in `docs/structure.md`. From the
      review of #130: default privileges that would give a right on a later table are refused
      (`ZN-H524`, the message names the revoke), a schema's owner counts as an escalation (`ZN-H435`),
      and `information_schema` is read by the trigger check; live in zn-server `tests/startup.rs`.
      Left open: `UPDATE` alone also takes `ACCESS EXCLUSIVE` on a tenant table (decisions 7.1 "No trigger
      right on any table"), and mr4-sec's other P2 (`ZN-H520` and `ZN-H434` as allowlists) has its own PR.
    - Tenant admission refuses held tenants only; suspension is checked in host resolution and the job worker
      separately, so the next channel that relies on admission admits a suspended tenant (rule 9). Branch
      `fix/server-p1`, merged (#82): admission refuses a suspended tenant (`ZN-H510`, answered as `404 ZN-H404`)
      from an in-memory view refreshed every `ZN_SUSPENDED_REFRESH_MS` through a partial index
      (`server-0004-suspended-index`); the job worker reads it through admission, one statement per poll, and
      fails closed while the view is stale; each read has its own deadline (`ZN_SUSPENDED_READ_MS`); the CLI
      reads the view too (decisions 7.1 "Suspended tenants listed while serving").
    - Readiness sends two statements per probe (one on the single control connection shared with host
      lookups), unauthenticated and unlimited, and its body names the tenant count and a command. One cached
      verdict for all probes, generic bodies. Same branch, merged (#82): one ping pair per `ZN_READY_CACHE_MS`
      (single flight, a failed or hung pair shared and cut at the interval), generic bodies, the dead "every tenant held" branch gone; also the trusted-proxy walk
      past `MAX_HOPS` counted as `too_long` (decisions 8 "Readiness is cheap").
    - `zn check` accepts the module names `zn` and `zn_*` (only `zn new` refuses `zn`), so a module table can
      collide with a framework table (`zn_tenant` plus `change` is `zn_tenant_change`) and block an install
      or a later framework migration. Refuse them in `zn check`; the planner reserves framework relations.
      Done (#83): `ZN-E340` in `zn check` and `zn new`, `ZN-M161` in the
      planner, for `zn_` and Postgres' `pg_` alike, the rule proven complete (decisions 7.1 "Reserved
      module names").
    P2 queued in order (the review's reports, ranked): the `Debug` gate's holes (done: tuple structs by
    their name, `plain`, `sealed`, `wrapped`, `master`, `ciphertext`, URLs and DSNs; a bare `key` stays out, it flagged
    30 cache, record and primary keys and nothing secret); job-level workflow permissions in `check_workflows` (done:
    a job grants only `contents: read` and `actions: read`); the scan schedule's age logged in Routines; partitioned tables must lead every key and index with
    `tenant_id` (with AUDIT-1); AUDIT-1 adds the audit records of `zn secret set` and `delete`, `zn tenant
    token --reset-password` and `zn maintain` drops; a `check_repo` gate for status rows that say "in review"
    or "in a pull request" about merged work and a test that every path `docs/structure.md` marks as existing
    does; the request-key meter (done, #103); trusted proxies proven for the sign-in limiter and the unknown-token
    allowance; rule 20 job outcome and sandbox time metrics; `every_company` gone (#98),
    a typed limit the renderer demands; one index for indexed plus unique; the TypeScript data checker
    refusing links like install (done: `lstat`, `ZN-M076`, #85); `defineModule` refusing the reserved
    names `zn`, `zn_*`, `pg`, `pg_*` (done: `ZN-M165`, #85); SDK-4; the concurrent DDL steps' lock wait (measure first); job visits side
    by side; shipped records batched; a per-compute source hash.
23. **P1 of the measured review of 2026-12-19** (System reviews below; the reports ranked the first three P1,
    the lead ranked the last two P1 as well; each item checked in the code by the lead; numbers from scratch
    databases of 100,000 tenants, 1,000,000 records and 100,000 companies, dropped after). In order:
    - Install reads each stale tenant's hold in its own transaction (`zn_install::hold::holds_among`, three round
      trips a tenant): 100,000 tenants on a release are about 300,000 round trips, some 36 s before any tenant
      moves. List the held tenants through `zn_held_tenants` in keyset pages and read only those rows.
      Merged (#96): listed once per run, one statement while fewer than 10,000 are held
      (1 and 100 stale tenants with none held cost the same), only the held ones read; a run's walk is 18
      statements in 14 round trips a tenant, was 22 in 17 (decisions 5 "Holds read once for every tenant").
    - Concurrent DDL (`CREATE INDEX CONCURRENTLY`, `DETACH ... CONCURRENTLY`, its `FINALIZE`) runs under the
      migrator's 3 s `lock_timeout`: a reader holding its snapshot 8 s, which the statement and transaction
      timeouts allow, fails the build with `55P03` after its whole scan and leaves the index invalid, and the
      retry rebuilds it up to six times. Run those steps with no lock timeout or a named long setting (their
      locks never block reads and writes). Same pull request (#96): `ZN_INSTALL_CONCURRENT_LOCK_MS` (600000,
      1000 to 86400000, `ZN-S397`) for every step that cannot run in a transaction, the DDL `lock_timeout` set
      again after it in its own round trip; an 8 s snapshot is outwaited and the index ends valid; also
      `Plan::psql_script`, the hashed script unchanged (decisions 5 "Concurrent steps wait longer"). Merged
      (#96); its NIT R-mig2 merged (#105): a mixed framework entry counts
      only its concurrent step's failures against the two tries (`Migrator::apply_marked`).
    - A role run binds every company id inline (`principal.rs` `every_company`, `compile.rs`): at 100,000
      companies a page of 100 takes 46 ms, 44 of them planning a 589 KB array, against 0.2 ms. Merged (#98;
      decisions 2.3 "Role runs in every company"): `Ctx::role_run`
      lists no companies and has no current company; a column of company ids compiles to `IS NOT NULL`
      (0.45 ms planning and 0.10 ms for that page, measured), any other int column to a probe of the company
      table; `$ctx company` fails closed; logic params `company: null`, `companies: []`; a schedule page
      sends one statement and one round trip fewer (18 and 13 for one record). Its follow-ups are item 24.
    - The control connection's role is never checked: `zn serve` with a superuser `ZN_CONTROL_DATABASE_URL`
      started and answered ready, so host lookups for unauthenticated traffic ran as the owner (rule 19). A
      start and CLI check like `check_pool`: the control role itself, not superuser, `BYPASSRLS`, an owner or a
      member of one, with a new `ZN-H` code and a test with the owner URL. Merged (#94):
      (`ZN-H520`, `startup::check_control` at start and in the CLI's control connection; decisions 7.1 "The
      control connection runs as the control role alone").
    - `zn serve` starts logging with `logging::init`, not `logging::start`: `ZN_LOG_FORMAT=json` is ignored,
      request lines carry a double prefix and the `ZN_LOG_QUEUE` bounds do not apply, while the help sends
      production to `zn serve`. Start it like zn-server's own main, with a test. Merged (#95)
      (`zn_cli::serve_logs`; the binary's test proves a JSON line, drained before exit).
    Also small and sure (fold into the nearest pull request): the job worker treats a stale held view as
    it treats a stale suspended one (framework work only; merged, #97); merged (#102): the control role loses `UPDATE` and `DELETE` on
    `zn_secret_check`; `zn secret` through the admission verdict (done, #115: `admission::admit` over the
    suspended view and the holds, called by `tenant_admission` and by zn-cli; item 25); `Db::secrets` refuses a limit
    above its maximum (merged, #99); the readiness ping gets a deadline above the point statement timeout
    (`ZN_READY_PING_MS`, merged, #101).
    P2 and P3 queued in order: the write window kept open across pipelined answers, with a live test on small socket
    buffers; an evicted connection with an unflushed tail no longer stalls accepting; the walk back of a
    recompute bounded with the planned fan-out job above 10,000 rows; the schema check's unsynced list as a
    capped count (done, #110); `tenant_ids` paged at start; job visits side by side; one `existing` read less per compute
    group, with a statement budget for stored computes; rule 20 sandbox, queue and job outcome metrics; the
    request-key meter totals per route (done, #103); the cargo-deny download retried (done, #109); a self-test or a reason for every
    `tools/*.py` (done, `check_tool_tests` in `tools/check_repo.py`); the shipped store read filtered and paged; the effect key's fallback hashed; a retry on the
    checkout of the CI jobs (one network error turned `main` red; done, #109). SQL-13, the keyset as a row comparison, is
    done, merged (#118; Next item 21; 989 buffers and 18.9 ms against 4 and 0.08 ms on a
    deep page, measured by the review).
24. **Follow-ups of the role run "every company" form** (review of #98, 2026-12-19). In order:
    1. Merged (#106): rule 17, a schedule page's writes cost two statements and
       two round trips per record. Back-to-back updates and deletes now form runs, one locking read that
       never waits (`SKIP LOCKED`, under a savepoint sent with it, cut at `ZN_LOCK_CAP` and at the bind
       limit) and one write, going op by op wherever that could answer otherwise, with the read's locks
       given back first (decisions 2.3 "Writes in runs"). A page of 100 updates 19 statements in 13
       round trips (216 in 211 before; 18 in 13 for one record), a page deleting 100 19 in 13 (315 in
       310), a confirm of 100 orders 9 in 7 (206 in 205), a purge of 100 9 in 7 (305 in 304);
       `PAGE_OF_100` is gone. Answers are unchanged, `ZN-H415` included (`write_runs.rs` compares every
       case against op by op, one test per static reason); `zn_write_runs_total` and
       `zn_write_run_ops_alone_total` count how runs went. Review of #106 folded in (the bind limit, the
       savepoint, the counters, the missing trigger tests).
    2. Merged (`ZN-E192`, #104): a `zn check` warning for a schedule whose role
       meets a read rule naming `$ctx company` (its model, a model its `reads` pass through, a parent they
       follow): a role run has no current company, so such a condition fails closed without a word.
    3. Merged (`ZN-E193`, a warning, #107): a `zn check` finding for `in` or
       `not_in $ctx companies` on an int column that is no reference, when a schedule's role meets the rule: a
       role run probes the company table there, and inside an `or` Postgres hashes the whole table (41 ms at
       100,000 companies, linear in companies; rule 18). Point at companies with a `ref`.
    4. Rule 17 gaps left by the runs (decisions 2.3 "Writes in runs"): creates in a write set cost one
       insert (and one readable check per `ref` field) per op, since one prepare call over a run's new
       rows could pass `ZN-L612` where one row per call fits; updates with `ref_many` links or a principal
       login change, and the cases a run leaves to one op at a time (a unique-rule field, a required field
       emptied, a reference to its own model, a scope with a subquery on what it writes, a logic path
       through the model twice, deletes reaching their own model), cost two statements per record. Creates
       need the logic input limit handled per chunk of a run first.
    5. Done (write-run follow-ups; decisions 2.3 "Writes in runs", "One statement's time"): the plan
       of the bind-limit test's run was measured right (the locking read one index scan, 15 to 22 ms at
       13,107 ids; the update one hash join, 600 to 660 ms, nearly all of it nine index entries per row
       on full pages). Its one CI failure (`ZN-H453`) was a shared runner past the 5 s statement bound,
       so that test's writers bound one statement at 15 s, stated in the test.
    6. A run's write can still wait on a row its read did not lock while it holds every row of the run:
       an update's foreign key check (`FOR KEY SHARE` on a record a value names, held by a transaction
       deleting it) and a delete's `cascade` and `set_null` rows. A transaction holding such a row that
       then writes a later record of the run deadlocks (`40P01`) where op by op waits in order. Measure
       first, then decide: lock those rows in the run's savepoint without waiting (a `FOR KEY SHARE
       SKIP LOCKED` read of the named records, a `FOR UPDATE SKIP LOCKED` read of the rows a delete
       reaches) or send such runs op by op (decisions 2.3 "Writes in runs", "Locks").
25. **P1 of the code review of 2026-12-19b** (System reviews below; read only, nothing built; the reports ranked
    none P1 but runtime's two, the lead ranked these and checked each in the code). In order:
    1. Done (write-run follow-ups, the review of #106 folded in): a short write (a commit between a run's
       locking read and its write taking a record out of a scope that reads another table) rolls back to the
       run's savepoint, takes back its notes (`Effects::undo`) and goes op by op, answering `ZN-H406` like
       op by op, where it answered `500`; delete runs lock `FOR UPDATE SKIP LOCKED` (`query::RowLock`), so a
       row a concurrent insert points at is skipped and replayed instead of waited for while holding the
       rest; the 64 savepoints are counted on `Tx` (`zn_sql::db::SAVEPOINTS`) and a run past them is its own
       outcome (`zn_write_runs_total{outcome="savepoints"}`), tested at 66 runs; a missed run's rollback and
       its held-or-gone read go in one round trip (five statements in three round trips more than its ops
       alone, was four). No budget changes (decisions 2.3 "Writes in runs").
    2. The control connection's check (`startup::check_control`, #94) refuses a superuser, `BYPASSRLS` and the
       owner, but not a control role that is a member of the app role or holds grants on tenant tables. The
       tenant policy keys on a session setting, so such a role could read any tenant on the unauthenticated
       host-lookup path (rule 19). Refuse both, with a test (`GRANT zn_app TO zn_control`); the guide names the
       rule. Done (#115, `ZN-H520`; decisions 7.1 "The
       control connection runs as the control role alone"): the same one statement (`ControlRole`) refuses a
       member of `ZN_APP_ROLE` and any privilege on a table under the tenant policy, itself, through any role
       it is a member of or through `PUBLIC`, at start and in the CLI; live tests for each of those, the
       membership and a column grant, and the CLI with the owner URL. Its review folded in (rule 19): the
       role read both checks share also refuses `REPLICATION`, the `pg_read_server_files`,
       `pg_write_server_files` and `pg_execute_server_program` memberships, and `CREATE` on any schema or
       the database, for the request pool (`ZN-H435`) and the control role alike, with a live test for each.
    3. Done, merged (#126; decisions 8 "Job and sandbox metrics"): module logic run time and queue wait per
       route (`zn_http_request_sandbox_*`) and on the request line, a call that ran out its deadline
       counted too (`Reply::taken` splits its wait from its run time); per job kind (at most
       `ZN_JOBS_METRIC_KINDS`, then `other`) outcomes, retries, run time, wait from due to lease (for an
       expired lease from its end) and logic time, each job in its own `job` scope; the queue depth on a
       timer (`ZN_JOBS_DEPTH_MS`, `ZN_JOBS_DEPTH_CAP`), each read bounded by the point statement timeout
       plus a second (`ZN-J711`, counted as a failed read). Statement budgets unchanged; the
       `zn-runtime/pool_call` bench gains a clock read per call (the perf job reports it).
    P2 queued in order: the install run records its finished tenants every page, not once at the end (a crash at
    tenant 90,000 of 100,000 redoes them all, and the doc comment says otherwise); the migration lock held only
    for the schema half (today `zn tenant create` waits out the whole data walk; design note first, it needs the
    first item); `ZN-E192` and `E193` read the schedule's own filter and `$ctx company` inside a list, through one
    rule selection shared with the compiler; `zn secret` refuses a `set_by` over its limit with a code (rule 18)
    and shares the admission function with the server (both done, #115, `ZN-G880` and
    `admission::admit`, with the `zn maintain` help marking retention and the audit anchors as planned and
    zn-engine's broken `every_company` rustdoc link fixed); AUDIT-1 (rule 19: `zn secret set` and `delete`, `zn tenant
    token --reset-password` write no audit record); the status-row gate (done: `check_status_rows`; only the history HEAD shares with the base counts as merged); a gate that every path `docs/structure.md` names
    exists (dropped: 55 of its paths are relative to a module or a sub-folder, all of them right, so the gate
    would be noise; the docs reviewer reads it); the effect key's tenant id hashed; a CPU deadline on `compile()`; job visits
    side by side; the shipped store read paged and reship's per-record `exists` batched; one `existing` read less
    per compute group; an evicted connection with an unflushed tail no longer stalls accepting; the remove ids of
    the SDK's records checked with `idOf` (done: remove, a child list's remove and its rebuild, a row without a bigint id
    is refused; `modules/data_check.ts` reads through O_NOFOLLOW and fstat and refuses a linked module.ts, `dist/`, manifest or bundle, ZN-M076, and runs only the bundle text it hashed); `pre_bash.py` blocks `git stash` without `-m`, `checkout --`, `checkout -f` and
    `restore` (done; `branch -D` stays allowed, the merge flow deletes merged branches); a self-test step under an
    `if:` or `continue-on-error` refused by `check_tool_tests` (done). The rest P3 (the private notes
    keep every report).
26. **SQL-14: `id` and the nulls of an all-descending order** (design: decisions 3 "Tie-break and nulls of a
    descending order"). The appended `id` turns descending when every term
    is descending, and such an order of never-null terms sorts `NULLS FIRST` on every term: the exact reverse of
    its ascending twin, so a backward scan of an ascending index serves it with the row comparison. Measured on
    1,000,000 rows: a caller's `-d` went from 7,272 buffers and 191 ms (a sort of the whole tenant) to 8 buffers
    and 0.16 ms; a page deep in a 50,000-row tie group from 229 buffers to 4. Old cursors of orders whose appended
    `id` flips answer `ZN-H457`; no shipped index changes. Done, merged (#133; decisions 3 "Tie-break and nulls
    of a descending order", *As built*): `registry::never_null` shared by the compiler, `paths` and the cursors;
    measured again on 1,000,000 rows, `-id` 15,400 buffers and 484 ms to 8 and 0.10 ms, `-d` 15,400 and 339 ms to
    54 and 0.11 ms; statement counts unchanged.

27. **P1 of the measured review of 2026-12-20** (System reviews below; scratch databases of 1,000,000 records and
    100,000 tenants and a fresh `zn migrate` with two tenants, all dropped after; the lead checked the top items
    in the code). In order:
    1. SQL-14 (item 26), measured wider than its note: `-id` alone sorts the whole tenant even with the primary
       key there (17,027 buffers, 670 ms, against 5 buffers, 0.09 ms with `NULLS FIRST`); a filter with `-id`
       314 ms against 0.10 ms. Build it first.
    2. The start's role checks, in flight on branch `fix/role-trigger-rights`: `ZN-H523` refuses `TRIGGER` on any
       table (a `pg_temp` trigger function works for every role through `PUBLIC`'s `TEMPORARY`, measured); the
       control relation check (`ZN-H434`) counts `MAINTAIN` (a `LOCK` on `zn_tenant` stopped every host lookup,
       measured) and judges every membership, not only one that may `SET ROLE` (an `ADMIN`-only member granted
       itself `SET` and read every tenant, measured).
    3. The control and pool role checks as allowlists: `ZN-H520` judges only tables under the tenant policy, so
       an owner's view over `zn_session` granted to the control role read both tenants (measured). Refuse any
       privilege on a relation outside the role's own set, with tests for a view, a materialized view and a
       function.
    4. A keyset page under a nullable first term costs its depth: the sales order list (`-ordered_at`, then
       `number`) 511,000 rows deep read 513,772 buffers in 248 ms; one statement scanning the dated range and
       the null group apart read 72 buffers in 0.19 ms. The same split serves a deep page inside a large tie
       group of a mixed order (10,194 buffers, 28 ms, 35,000 rows into a 50,000-row group). Design merged (#134;
       decisions 3 "Keyset pages split by runs"); building on branch `perf/keyset-split`: zn-sql `keyset::split`
       and the chain of materialized parts, zn-engine `Model::held` (`registry/held.rs`), zn-server
       `ZN_KEYSET_SPLIT_BRANCHES` (9, 1 to 61) and the split of a continued search page; zn-sql `tests/keyset.rs`
       walks every class of order live and `tests/plans.rs` plans the branches at depth.
    5. P1, from the review of #134: while a field is made optional, an old instance still reads it as never null,
       so its pages of a `NULLS LAST` order (and its counts) skip the rows that turned null meanwhile, a silent
       drop against rule 18, with or without the split. Recommended fix (decisions 3 "Keyset pages split by
       runs", *A field made optional during a rolling deploy*, option a): the install run records the column as
       nullable, every instance reads that set at start and on a jittered refresh like the holds refresh, the
       view is used only on a leased scanner and only while its age plus the scanner's wait and timeout fits the
       run's wait `G`, every other path treating every required sortable field as nullable (fail closed: speed,
       never rows), and the run waits
       `G` (a few tens of seconds) from its record's commit before it drops `NOT NULL`; the first framework
       release with it refuses to relax a sortable field in the same deploy. Design note, then build.
    P2 queued in order: the time zone cache (`zones.rs`) holds 1,024 of Postgres's 1,198 names and caches unknown
    ones, so once full every request for an uncached zone reads `pg_timezone_names` (40 ms, measured): read the
    whole view once per quarter hour; the install run records its finished tenants every page (item 25 P2,
    checked again in the code); a statement budget for a job round over N tenants; the effect key's tenant id
    hashed; a CPU deadline on `compile()`; every start reads all tenant ids (100,000: 21.8 ms, 589 KB) and a
    held tenant costs three round trips (100,000 held: about 57 s under the migration lock); a create's
    independent link and scope checks in one wave (21 statements in 20 round trips today, rule 17); the CI test
    step split into build and run with its own timeout; the guard's `git grep` checks self-tested with a
    failing `git` (done, merged (#132)); `modules/data_check.ts` linear lookups and a read size limit; the escalation check counting
    owned functions, types and operators; the role checks also on the session probe; control_table() revokes
    from the app role too (a default UPDATE/DELETE to the app role lands on later control tables until the next
    start's H434; rev130b on #130); AUDIT-1. The rest P3 (the
    private notes keep every report).

Follow-ups from merged work (small, each its own pull request or folded into a nearby one):
- `modules/data_check.ts` (measured review 2026-12-20, item 27 P2): linear lookups (one key index per module and model for references, load order and the stand-in ids of logic batches; a test counts the `key` reads of 60,000 records), a 32 MiB byte limit per file read (`ZN-M095`), bad manifest JSON and a `logic.file` outside `dist/` reported as findings (`ZN-M076`): done, merged (#131).
- Mail (#3): a test pinning what `ZN-E309` does when there is no principal; a test that runs every Unicode `Cf`
  code point through the Rust format-character check (or a Unicode version bump chore); the `E308` and `E309`
  constants in numeric order in `check.rs`.
- Streamed reads: a read route for deferred values; keep the scanner on a byte cut.
- Recompute deadline (owner chose option B): merged (#19). Its follow-ups, the audited hold release
  (`zn tenant release`) and halving on `logic.memory`, are merged (#21, eb6f219; row
  above).
- Observability: wire `EgressShares` when the server gets an `Egress`; assert waves failed and open in the metrics;
  the log queue preallocates 1024 entries while `ZN_LOG_QUEUE` defaults to 8192, so align them.

### Background by area (older list; cited elsewhere as "background item N")

The numbered list below is the background of what was built and what remains in each area; where it
disagrees with the order above, the order above wins.

1. Batch B is done (auth #4, server #6, runtime #7/#9/#10, engine ref guard #8, code map #11, logic
   contract #12). The `disabled: [...]` contract is done (row above, decisions 5): `models/` and `logic/`
   files today, `views/` joins the allowed folders when views land. The install executor must call
   `Plan::has_disabled()` and refuse a dev build on a non-dev database, and record
   `zn_schema::installed_after(installed, target)` as the installed state: done in `zn-install`
   (row above), which also fixed owner renames for disabled extensions by the owner's stable key, in
   `installed_after` and in the SDK (`keptByDisabled` gets the owners' current ids from their
   lockfiles, `build.ts` `ownerIds`). Final-review follow-ups of #6 are done: retry 40P01
   in the migration runner (shipped-data loader row); the probe test, the `ref_many` pointer positions
   and the refusal of an app role that can `SET ROLE` to an owner or superuser (logic wiring row).
   Module base follow-ups (#20; the shipped data comes from Unicode CLDR 49.0.0 since #24, 66a0154,
   notice in `modules/base/NOTICE`; the shipped-data loader and `zn_module_data` are done, row above):
   a zn-install trial-load test over modules/* that also calls base's logic in QuickJS (`companyAllowed`
   with nested companies, `currentUser` with a user id above 2^53); self-service company and time
   zone switch limited to the caller's own row; a tenant default language and readable recipient language
   for documents and mail; field-level read for a colleague's login.
2. Server follow-ups from the PR #6 review: the uncapped count pulls up to 10,000 ids to the server
   (`records/read.rs`) and then probes one row at offset 10,000 (one `count(*)` over a limited subquery
   is cheaper); deep `offset` paging
   needs a cap or keyset paging; hyper header-read timeouts and connection limits are set at
   deployment (proxy) until the server sets them; `rich_text` sanitising and `email`/`url` validation
   on write; cap the links loaded per `ref_many` field per page (or a row budget, signalled in the
   response), since `records/links.rs` reads every link of up to 10,000 sources; once `base:user`
   exists, treat `created_by`/`updated_by` as refs in `records/fields.rs` `Selection` so reads hide
   users the caller cannot read.
   Small follow-ups: the killable worker process as the logic engine's last-resort limit (decisions 2.1)
   and isolated JS workers with no network, credentials or secrets (decisions 10); enforce the build-script allowlist (decisions 10; rquickjs-sys runs `cc`), `physical::Catalog` iterator (retired-name reuse),
   bundle `spec/manifest.schema.json` with the SDK; zn-auth follow-ups: the session sweep itself is done
   (`zn_auth::sweep`, run by the `zn:sweep` job), its server wiring is done (#30, 5f0027d); breached-password checks
   on new passwords (needs zn-egress), the sign-in limiter to Valkey when the server scales out, NFC
   normalisation of logins and zeroizing password buffers (each needs a dependency: argon2's `zeroize`
   feature, a Unicode normalisation crate).
3. Batch C: module `base` (users, roles, companies, currencies, countries, languages, units, user
   preferences for dock, widgets and layouts), install/upgrade end to end with the migration executor.
   The module logic contract landed first (decisions 2.1 "Values in logic", 2.2, 7.1 principal). Next,
   in parallel, each against that contract: (a) the `zn` CLI (`zn migrate` and `zn plan` call
   `zn_install`; `zn tenant create` must run `Executor::run` for the new tenant, since startup moves only
   the tenants that exist then; a `zn` command sets the dev flag through `Executor::mark_dev`); (b) the
   install/upgrade executor (row above). Executor follow-ups (PR #19 review): a retired field keeps its
   index until a purge; `logic-wiring` moves `recompute/load.rs`, `values.rs` and `calendar.rs` into
   `crates/zn-logic` and unifies them with `records/values.rs` (the fourth date implementation goes with
   it); a recompute page now locks its rows as it reads them (R3, decisions 5 "Recompute pages"); rows
   the previous release writes after their page was recomputed
   keep stale values for new stored computes until the next recompute (re-run release N's recomputes when
   it is contracted, forgetting every tenant's `zn_tenant_sync` row or entering the contract in the run's
   key, so the skip of tenants already up to date does not pass over them); every start walks every tenant under the migration lock even when nothing
   changed (R2 skips the tenants already up to date; decisions 5 "Tenants already up to date"); the migration-lock wait
   logs nothing while it polls; a module removed with `Options::downgrade` and later added back plans
   `CREATE TABLE` over its retired tables (keep removed modules' retired ids in the release state); the
   manifest SHA hashes the serialised struct, so a new manifest field recomputes everything;
   per-tenant failure isolation and data-step retries: done (`feat/tenant-isolation`, row above);
   its follow-ups: the server read holds only at startup (fixed: refreshed every `ZN_HOLDS_REFRESH_MS`
   through `zn_held_tenants`, `fix/holds-refresh`, decisions 7.1 "Held tenants listed across tenants");
   `zn migrate` and `zn` status output should list
   held tenants with their code; the job worker calls `zn_server::admission::tenant_admission`
   before acting for a tenant (merged, #30, 5f0027d); `zn tenant create` and `zn tenant token` do too: they read the tenant's
   hold and refuse it with `ZN-H426`; the in-process router refuses it through the admission layer); an explicit command to release a hold when only a new
   release can fix the tenant's data (`zn tenant release`, merged in #21);
   an `expanding` release that fails the same way every run has no way out but a hand edit: add an
   explicit abandon (`zn migrate --abandon <id>`: drop the objects it created that the settled catalog
   lacks, refuse when one holds data, mark the row abandoned; this also covers a first install that
   stopped part way, when no release is settled yet and any changed target gets `ZN-M086`);
   (c) logic wiring: done (row above); its follow-ups: `ai: confirm` dry runs and proposals with the
   AI channel; updates of `children` through the parent; action `reads` through relations are cut to
   rows the caller may read but untested beyond one level; a principal model change of `roles`,
   `companies` or `active` takes effect at the next request (no cache to drop yet); runtimes are loaded
   per (tenant, module) lazily, so the first call of a tenant pays the trial load (about 0.3 ms);
   time-zone lookups all expire
   at the quarter hour, so let one lookup per name run at a time; the server tests drop the spec
   examples' `check` constraints until the planner renders them (`ZN-M060`); a test of a cascade
   reaching rows watched from another owner (the code notes them, no fixture has such a path yet).
   First-user bootstrap per tenant: `zn tenant create` and `zn tenant token` (decisions 7.1 "First
   user of a tenant"). Follow-up, an announced zn-auth contract change: a per-session absolute cap
   that touching a session never extends, and a setup-only session scope that only the password route
   accepts, so the bootstrap token can do nothing but set the password. The `zn` CLI's planned
   commands not built yet: `zn docs`, `zn import`, `zn mcp`, and migration tests in `zn test`.
   Follow-up: `zn tenant token --reset-password` is recorded only as a warning on stderr; write a
   persistent `zn_audit` record once that table exists, and optionally a zn-auth "set by bootstrap"
   marker on the credential, so a reset is visible to the tenant's administrators.
   Module `base` is done (row above). Its follow-ups: move the data-file checks of `modules/data_check.ts`
   into `zn-build` or `zn check`; CI also runs `zn check` and `zn test` over modules/ through the CLI
   (`crates/zn-cli/tests/modules.rs`), next to `crates/zn-engine/tests/modules.rs` and the node:test
   logic tests; guard
   `created_by`/`updated_by` like refs now that `base:user` has read rules (background item 2): every
   reference model shows admin user ids to `base:user` callers who cannot read those users (rule 9),
   so keep it high. Also: `zn_install::bundle::check` trial-loads every bundle at install (a local
   probe on modules/base passed: hash, QuickJS load, exports), but nothing in CI runs it on
   `modules/*`: add `crates/zn-install/tests/modules.rs` looping over modules/ with two real calls
   (`companyAllowed` with nested `companies`, `currentUser` with a user id above 2^53), since the
   logic tests run under V8 only (zn-install's owner); the language of a recipient for documents and
   mail (`base:user_preference.language` is readable by its owner only, so a job or another user
   sending to someone needs a framework read of that one field, never the whole preference row);
   a tenant default language (empty means English today); a self-service path for a user's own `company` and `tz`, which must stay on the principal
   model that only admins write (a framework "switch company / set time zone" write limited to the
   caller's own row and to `$ctx companies`, or the current company kept per session); field-level
   read for a colleague's `login` (pii, shown to every `base:user` by the colleagues rule). Decided in
   the review: admins hold no rights on other users' `user_preference` (a user's workspace is theirs;
   deleting the user cascades). Done (#29): typed filter paths offer the system
   columns the engine filters on (`id`, `version`, `created_at`, `updated_at`, `created_by`,
   `updated_by`; SDK `SystemColumns`, `FilterPath`), so base's `member_companies` rule is typed on
   `Company` without `modelRef` (compiled manifest unchanged); administrators are account-wide
   (decisions 7.1) without a rule of their own: `base:admin` holds the read right on companies and
   users with no grant rule, so `rules_at` in `crates/zn-engine/src/compile/access.rs` gives it every
   row, proven by `base_access_matches_decisions` in `crates/zn-engine/tests/modules.rs` (TRUE for
   every operation). Follow-ups of #29: typed `order` terms on system columns (the engine accepts
   `created_at` and the others; the SDK's `OrderTerm` and its `known("order")` check do not yet); a
   test tying the SDK's system-column classes to the engine's `SYSTEM` classes; system columns in
   `Path` for logic `reads` and compute `depends` (zn check accepts them there, embed rejects them).
4. Batch D: platform (jobs, files, mail, PDF, sequences, money/i18n, audit/history, webhooks, search
   providers for the launcher, AI + MCP). Egress is merged (#36); step 0a contract (`feat/contract-0a`, about half
   done) resumes now that the authoring contract has landed. Owner answered
   O1-O7 on 2026-11-25 (decisions 4 "Platform choices"); secrets can start with the key file.
   Mail M0-C4 (branch `feat/mail-sdk`, handoff kept in the private notes; decisions 4 "Mail
   definitions"): manifest `mails`, `mailboxes`, `capabilities.timeline` roles and action `sends`; SDK
   `mail(...)`, `mailbox(...)`, `ctx.after.mail` recorded as the `send_mail` op; zn check ZN-E300-E306, E308 and E309
   (E307 reserved), SDK ZN-M105-M108; the sales example's `send_quote` action and `quote_sent` mail.
   Tests: crates/zn-engine/tests/mail.rs (every code at its pointer), send_mail parsing in zn-runtime,
   packages/sdk/test/mail.test.ts. Merged (#3). Next (mail N1): the server applies
   `send_mail` (today refused with logic.contract), the limits (50 extra addresses, 200-character
   key) become operator settings, `at` gets a bounded far-future limit, and the host re-checks `sends`,
   the record's model and readability and the caller's mail roles. Mailbox writes of inbound text need the untrusted flag before any AI
   path reads them (AI contract, E251/E307).
5. Authoring contract (owner, 2026-11-25; decisions 4 "Module authoring" and "Views"): merged (#40,
   c542d73; branch `feat/authoring`). Codes
   ZN-E230-E236, ZN-M047-M055, ZN-M092-M094 and ZN-H427. Built: one file per model with sections (SDK
   `model()` / `extend()`, field chains, glue, the per-record runtime, the typed registry); modules/base
   and every spec example moved to it; `formula`/`get` computes; the typed condition language, refusing
   JavaScript operators (ZN-M048) and anything outside the recorded-lambda grammar
   (`packages/sdk/src/grammar.ts`, ZN-M092: a helper's `===` or `?:` would record one branch); recording
   interprets the parse (`interpret.ts`) and runs no module code, a module file may give `today`,
   `always` and `never` no meaning but the SDK's (`shadow.ts`: every `.ts` file but tests read with
   TypeScript's own parser, after Node's own type stripping, as an ES module, in a bounded child
   process before the sandbox starts, which loads only the bytes whose SHA-256 the parent took;
   rev40h, rev40i), the sandbox's result carries an HMAC under a per-run key and only `finish` can
   exit, its Hmac is keyed before any module code runs and stream prototypes are frozen (rev40j),
   definitions are fixed when made (checked and recorded from one plain-data copy that runs no module code, a snapshot the build reads, bounded in depth and size by settings (depth at most 1,000, stack safe; an array counted by its length before its keys are listed), and a best-effort freeze; rev40j, rev40k), and the Node pin is enforced at build
   time (a version gate on `.nvmrc`'s Node plus a startup probe that every route to fd 3, the TCP
   handle's too, is refused; rev40i, rev40j), every module file loads as a `.ts` ES
   module (ZN-M094: no CommonJS, `.cts`, `.js`, test file), the loader's hooks (`hooks.ts`) fail closed
   on the importer and compare only strings computed before module code runs (in-thread: off-thread
   hooks need `--allow-worker`), the sandbox relies on `--frozen-intrinsics` plus `sealGlobals`
   freezing every other global and constructor prototype (`URL`, `TextDecoder`, ...; rev40h), and the
   SDK and the hooks use built-ins captured at load (`primordials.ts`); with the
   SDK's conditions, formula values, dates and `me` values branded so nothing else is taken, the SDK
   classes on the recording path frozen, conditions and formula values built only through private
   factories (exported as types only) with deep-frozen ASTs, proxy values refused and list values
   copied by index, and a formula field named like a formula value's member refused (ZN-M093);
   `follow` (checked in the engine and on Postgres, the spec example's lines follow their order);
   action `when` (ZN-H427), checked with the ids and then held by the batch load, which reads the
   records with `when` and `FOR NO KEY UPDATE` (no statement more when `reads` names an own field,
   one when it names none), so a record changed by another
   request is waited for (at most the writers' `lock_timeout`, then `409 ZN-H454`) and refused, also for an action that writes only other records, and a
   deleting action answers ZN-H427, never "not found"; action `writes` (ZN-E234/E235, enforced in the
   runtime and the server; present it is never empty, so it cannot read as "any field"); reads outside
   `uses` throw ZN-M052 at run time at any depth through relations; logic path lists bounded
   (ZN-E236: at most 64 paths per `depends`/`reads` list, each at most 4 fields long); `zn test` on
   model and lib files with `@znova/sdk/testing`; compute purity (ZN-M051); `zn new model` in the new
   style; module loading on its own deadline (`Limits::load_cpu`). Benchmarks measured, not gated yet
   (decisions 2.1, under load: per 10,000 records a formula 99 ms, a sum over 50,000 lines 265 ms, a
   check through a ref 204 ms, an action 115 ms). Open, decisions 11: the 1M-row fan-out benchmark with
   recompute above 10,000 rows as a job, and the authored benchmark as a CI gate (rule 20); computes
   inside actions; `writes` for creates; formulas in SQL (`Expr`, the next contract). Then the
   shipped-data cycle fix (two passes inside one transaction for files that reference each other;
   required-both-ways cycles refused).
6. Round trips (CLAUDE.md rule 17; a bug to fix first, research in the private notes).
   Today on main: open a form 28-32 statements over 6 HTTP calls, a list page with count 16-17, create an
   order with 5 lines 37, update one field 10 (23 with computes), an action on 100 records about 311,
   plus 2 for sign-in on every request; every statement is planned fresh. Targets: form 1, list with
   count 1, create/update 1 (2 with sandbox computes or logic constraints), any action 2, sign-in 0 on
   a cache hit. Work: the statement counter gate first (zn-testkit), then composed reads, pipelined
   write sets with SQL verdicts (version, scope, refs), prefetch plans, prepared point lookups, the
   principal cache; fix the undocumented INSERT ... RETURNING row order (apply.rs). Latency budgets as
   CI benchmarks.
   Part 1, reads (merged, #38, 2faf65c; branch `feat/roundtrips-read`): the gate (`zn_sql::meter`,
   `zn_testkit::Budget`, one exact budget per endpoint in `crates/zn-server/tests/roundtrips.rs`);
   the principal cache per session (decisions 7.1 "Principal cache": 0 round trips on a hit, bound
   10 s); every read one statement (`zn_sql::query::Read`, `records/graph.rs`: a form with its lines
   and every display name 1, a list page with its count 1; `refs` lists every referenced record,
   `null` for a model without a display field (owner, 2026-11-28); decisions 7.1 "Reads as built"); point
   lookups prepared per reader with no extra round trip (decisions 8). Left from the audit: request
   pool timeouts (`statement_timeout`, `lock_timeout`, `idle_in_transaction_session_timeout`) and a
   cancel on deadline, and a response byte budget: one read may return 10,000 rows, each with up to
   1,000 related rows per related field (`RELATED_CAP`), so the answer needs a size limit and paging
   of related lists (both contract changes). Part 2, writes and actions
   (pipelined transactions, checks as SQL), follows the authoring contract.
   C5a answer budget, static part (merged, #45, 67c0d5c; branch `feat/answer-budget`; decisions 3 "Answer budget"):
   zn-sql `Read::cells`, `MAX_ANSWER_CELLS` (250,000) and `ZN-S332` checked first in
   `Db::read`/`Tx::read`; zn-server default selection without `ref_many` on `search`/`read`,
   `related_limit` (1-1,000, default 50 on many, 1,000 on one), `422 ZN-H450` with a `limit` and a
   `related_limit` that both fit, group cells within the budget, the A1 gate (`tests/answers.rs`), a
   refused read sending 0 statements and the worst-case cells per route (`tests/roundtrips.rs`).
   Owner questions 2 and 6 use the recommended defaults, accepted by the lead for now.
   Release note (client contract change): `search` and `read` without `fields` no longer return
   `ref_many` fields (name them in `fields`); related lists on `search`/`read` are cut at 50 rows by
   default (`related_limit`, up to 1,000; `GET .../records/{id}?related_limit=n`), the cut named in
   `more`; a read whose answer could exceed 250,000 values answers `422 ZN-H450` with the fixes.
   The SDK client types (`packages/`) should mark `ref_many` present only when selected (TypeScript
   builder). Also in the release note: a `limit` above 10,000 on `search` or `group` is now refused
   (`400 ZN-H402` at `/limit`) instead of cut to 10,000. Follow-ups: a write's answer (`write.rs`
   through `read::one`) still reads with `related_limit` 1,000, since `one()` drops `more` (CN 5.5
   wants 50 with `more`); a `ZN-H450` there answers after the commit (`write.rs:152`), so a client
   may retry a create that was committed; a generic `ZN-S332` mapping in `error.rs` for reads outside
   the record routes (today a 500); count `ZN-H450` per route (rule 20, with C5b); C5b (byte budget,
   streaming, memory in flight).
   The budget covers every `Read` only: `Select` and `Aggregate` are not budgeted. Callers with
   `limit: None` (review of #45, 2026-12-04), unbounded unless noted:
   zn-logic `load.rs:163` `pairs` (child and link rows of a batch's parents: fan-out), `effects.rs:287`
   and `:359` (rows referencing the ids, by a non-unique column: fan-out); zn-server `principal.rs:226`
   (a user's companies), `:270` (a user's roles), `:319` (every company of the tenant; gone, item 23),
   `records/apply.rs:550` and zn-install `shipped/load.rs:553` (the link targets of one source: one
   record's `ref_many`, at most `MAX_IDS` per write through the API, unbounded in the table);
   zn-install `shipped/store.rs:106` (every shipped record of the tenant), `roles.rs:136` (every role
   record), `record.rs:73` and `:283` (installed modules, one module's steps: bounded by what the
   manifests declare). Bounded by an id list on the primary key: zn-logic `load.rs:115`, `:392`,
   `effects.rs:388`, `:544`; zn-server `records/action.rs:138`, `links.rs:56`, `apply.rs:518`;
   zn-install `shipped/load.rs:238`. `group` is an `Aggregate` bounded by its `limit` (at most
   10,000 x 16 values); the exact `count` is one row.
   The C5a release note above is superseded by "No data caps" (item 11): nothing is refused for
   its size any more.
7. Design prototype (alongside backend work, branch `design/desktop-prototype`): the home is built per docs/design.md (owner photo, liquid glass, minimal clock, desktop-style dock, light/dark sheets); the launcher overview, tab redesign and motion pass are done; next the owner's launcher list (screen shrink/grow overview, focus model, result-card alignment) and the audit. Reports/mail are recorded in decisions (owner, 2026-11-22).
8. Frontend phase after the backend milestone: design in Open Design from `docs/design.md`, then the
   client, then `zn ui`; then the held UI-realtime functions.
9. Scale (audit 3, 2026-12-05): production at scale with many tenants,
   very large tenants, many instances and many clusters. The owner decided Q1 (each cluster, a cell, gets
   its own 2^40 id range now), Q2 (opt-in `scale: "large"` hash partitioning by tenant into 16 parts; the
   change log, finished jobs and audit partitioned by time, partitions created ahead automatically), Q3
   (a small fixed set of reviewed `SECURITY DEFINER` functions returning only tenant ids and counts, the
   documented exception to rule 8) and Q6 (a separate `zn migrate` step in production, servers only check
   the schema version, single-machine self-host may migrate at startup); all recorded in decisions 2.3, 3,
   5, 7.1, 8, 11 and 12 as planned. Briefs (private notes): `cross-tenant` (X1, merged as #49, being
   reworked; C3 merged as #44), `cells` (P1 cell ranges early, before production
   data; then placement and the tenant move tool), `partitions` (after `order-index`, before
   `text-search`; then finished jobs by time), `migrate-out` (after `admission`, before `boot-sync`),
   `change-log` (the cursor that tracks in-progress transactions, before batch D R2's writer part),
   `scale-out` (trusted proxies before any multi-instance deployment; tenant-affine routing, Q4 decided
   2026-12-05) and `realtime` (NATS fan-out, Q5 decided 2026-12-05). Amended: W1 F1 (due listing through
   `zn_due_tenants`, lease indexes, spread of firings), W2 `waves` (`DdlOp::Function` comes from
   `cross-tenant`), W2 `formula-engine` (delta recompute for stored sums), batch D R2 and R6.
   `cross-tenant` (branch `feat/cross-tenant`, PR #49): built `DdlOp::Function` (`Security::Definer`,
   `Volatility`, the reviewed list `ddl::DEFINERS`, `ZN-S389`/`ZN-S391`), `DdlOp::CreatePartialIndex`, the
   `sql-0001-across` migration, `zn_sql::across` (`Db::due_tenants(after: Resume, limit, scan)` ->
   `Due { tenants, resume: Resume { ready, leases, schedules } }`, three halves each round robin with its
   own marker, the poller passing all three back; `Db::queue_depth`; `ZN-S390`), `ZN_ACROSS_ROLE` with the
   `ZN-H497` start check (also the functions' real owner and no other definer), and the jobs list in the
   CLI's migrations (decisions 7.1 "How it is built"). Review fixes of #49 compiled and tested (each half
   past a held tenant, buffers and the 0.3 point 4 numbers measured into decisions 7.1), then rev49b's
   (the start check finds the reviewed functions by signature and refuses anything else the across role
   owns, the function op drops old signatures, buffers after churn, the wrap path over 100,000
   schedules); next: re-review, then merge. W1 F1 `jobs-fair` switches its due listing to `Db::due_tenants` and merges after it. Open
   for W1 F1 (`jobs-fair` fixes them in code): the schedule half is fair only while every due schedule
   row of a listed tenant is moved past `now()` by the visit that follows (decisions 7.1). Held and
   suspended tenants keep it (next firing, `missed`); four paths still leave rows overdue: a tenant at
   its share is never ticked; a failed tick; a cron with no next firing, or a schedule the worker does
   not know; more than `scan` rows due at once.
10. **Required, not optional** (owner, 2026-12-05: "dynamic at any cost"): per-currency rounding. Money
    formulas use a fixed decimal scale for now; the decimal places must come from the record's currency
    (decisions 4, the currency declaration R3) and replace the fixed scale.
11. Data is never capped (owner, 2026-12-05; CLAUDE.md rule 18). Sessions: touch `last_seen` once 10%
    of the idle window has passed (decisions 8, owner question 20): done on `feat/fair-shares`
    (`ZN_AUTH_TOUCH_PERCENT`, decisions 7.1).
    The record API part (merged, #48, 44690e4; branch `feat/no-data-caps`; decisions 3 "No data caps", 7.1 "No cap
    on a user's companies"): pages cut to the answer budget before sending (`records/page.rs`, rows
    first, then related rows, 0 statements); keyset cursors (`zn_sql::keyset`,
    `records/cursor.rs`, `400 ZN-H457`) on `search`, `read` and `group`; one related list paged by
    `POST .../records/{id}/related/{field}` (1 statement); operator settings `ZN_ANSWER_CELLS`
    (`DbConfig::answer_cells`), `ZN_PAGE_MAX`, `ZN_RELATED_PAGE_MAX`, `ZN_COMPANIES_INLINE`,
    `ZN_CURSOR_MAX_BYTES`; `$ctx companies` above the inline bound as a membership `EXISTS` on the user's links. `ZN-H450` stays
    only for one record too wide with no related rows. Tests: `tests/answers.rs` (the A1 search and
    read walk 2,003 users and 1,000 ids, each once while the data does not change (decisions 3 says
    what a walk gives under concurrent change); real sorts walked 7 at a time match one big read;
    show more walks 1,200 links and 2,500 child rows; `limit` 10,001 is 10,000 rows or groups and
    `next`; one record too wide is `ZN-H450` with 0 statements), `tests/principal.rs` (5,001
    companies, the same counts as the array and as the `EXISTS`), zn-sql `tests/plans.rs` (a deep
    keyset page is an index range),
    `tests/roundtrips.rs` (pages after cursors and show more 1 statement, a bad cursor 0; every
    existing budget unchanged), engine `tests/modules.rs`, unit tests in `page`, `cursor`, `keyset`.
    Release note (client contract change): `search` and `read` answer `next` and take `after`;
    `group` answers `next` and takes `after` (groups were cut at `limit` with no sign before); `more`
    is now `{"<field>": {"<record id>": "<cursor>"}}` (was a list of ids per field); a `limit` above
    `ZN_PAGE_MAX` (10,000) is a full page and `next` (was `400 ZN-H402`); `related_limit` above
    `ZN_RELATED_PAGE_MAX` (1,000) lists that many and names the rest in `more` (was `400`), 0 is
    allowed; a read over the answer budget is a smaller page with `next` (was `422 ZN-H450`); a
    write's answer carries `more`, and so does `GET .../records/{id}`: a list named there was cut and
    must never be written back as the whole set; new route `.../records/{id}/related/{field}`
    (`limit` at least 1); `after` with
    `offset` is `400 ZN-H402` at `/offset`. The SDK client types (`packages/`) need `next`, `after`,
    the new `more` shape and the route (TypeScript builder). route-limits keeps its offset cap
    (H461), now with `after` as the way past it; its keyset part and H465 are done here.
    **Required follow-ups** (data caps left, outside the record read API):
    - Done on `feat/waves` (item 12): `ref_many` writes take a delta form, `{"add": [...],
      "remove": [...]}` beside the whole set (decisions 3), so a record holds any number of links
      (`tests/answers.rs`, 5,000 links). Release note (client contract, additive): a `ref_many` value
      may be that object; the SDK client types (`packages/`) need it.
    - Done on `feat/fair-shares`: `/auth/me` lists at most `ZN_COMPANIES_INLINE` companies with
      `companies_count`, `companies_more` and `companies_after` (the last id listed when more
      follow); the client reads the rest by keyset (`id > companies_after`, `id in $ctx companies`,
      sorted by id) through a search of the company model (`roundtrips.rs` CELLS bounded). Release
      note (client contract, additive).
    - Next, its own contract PR after `feat/fair-shares` (lead, 2026-12-12): logic params.companies:
      inline up to ZN_COMPANIES_INLINE, above that `companies: null` + `companiesCount` and a paged
      companies handle for logic that must enumerate (never a silent cut; membership checks use
      me.companies conditions -> EXISTS); SDK Params type + server together
      (`records/apply.rs:73`, about 1 MB at 100,000 companies today).
    - Actions take at most 1,000 ids (`records/action.rs:86`, `records: many`): an action over every
      record a filter matches runs as a job (C4b-C4d fan-out).
    - Input limits that are named constants, not yet operator settings: `MAX_IDS` (1,000 ids in one
      request), `MAX_HOPS` (4): move them to `ZN_*` settings with route-limits' body caps (`group`'s
      `MAX_TERMS` is `ZN_GROUP_TERMS` now, beside `ZN_ORDER_TERMS`). `MAX_LIMIT` (10,000, the
      renderer) is the ceiling of `ZN_PAGE_MAX`. The caller filter limits are settings now
      (`ZN_FILTER_NODES`, `ZN_FILTER_LIST_VALUES`, `ZN_FILTER_VALUES`; decisions 3, beside
      `ZN_ORDER_TERMS`).
    - The principal reader still loads a user's companies whole (`principal.rs`, an unbounded
      `Select` of the user's own links, needed by `Ctx::for_user`): `bounded-selects` must not cap it.
    - Metrics (rule 20, with `obs`): pages cut to the answer budget, `ZN-H450` and `ZN-H457`, per
      endpoint and tenant.
    - Raise the `ZN_ANSWER_CELLS` ceiling (2,500,000): answers stream since C5b; it waits for the decoded size per value to be measured.
    - A nullable leading sort key gets no keyset range (its nulls sort last, outside any `>=`), so a
      deep page on it among the values filters in index order from the first row (inside the null
      group its order's index starts at the nulls, SQL-5): a split scan (the values, then the nulls)
      with `order-index`.

12. Open work (2026-12-08): PR #49 (`feat/cross-tenant`, X1: the reviewed cross-tenant functions and the
    `zn_across` role, decisions 7.1, rule 8), review fixes compiled, waiting for re-review; `feat/jobs-fair` (F1, job fairness on
    `Opening` and `DbConfig::jobs`, then the due-tenant listing from #49), no PR yet; the design prototype
    (item 7, `design/desktop-prototype`). After them: the rest of item 9's briefs (`cells`, `shares`, `waves`,
    `formula-engine`, `route-limits`), the required follow-ups of item 11, and C5b.
    C5b (`answers-stream`, branch `feat/answer-stream`, PR #67, 2026-12-12/13; decisions 3 "Bytes
    and memory in flight", 8): reads answered row by row from the driver's row stream (zn-sql
    `db/read.rs`), each row counted as the JSON the server writes from it (`db/read/size.rs`: values
    exactly, keys once per read from the longer of the column's name and the name written
    (`query::Read::names`, so a renamed field counts its new name), decimals from their header
    before decoding and their text charged first, record braces, `refs` entries, `more` and
    `next` cursors and `deferred` entries from bounds; the server checks every answer's body
    against its count),
    a page ending before the row that would pass `ZN_ANSWER_BYTES` (16 MiB) with `next`, a first row
    over it alone fitted (related rows that fit, the rest in `more`; its largest values that are not
    sort keys left out: `null` in the record and their own bytes in a top-level `deferred` side table,
    also on a write's answer), never refused for size; answer memory per pool (`db/memory.rs`,
    `ZN_ANSWER_MEMORY` 256 MiB in 64 KiB permits of `zn_fair::Fair`, a tenant at most half, the first
    permit before sending: `ZN-S335`, `503 ZN-H452`, 0 statements; a row charged its wire bytes plus
    twice the larger of its wire bytes and its JSON, the JSON and nested values after decoding, so
    a numeric row holds about five times its wire bytes), owned by the response bytes until hyper frees them (`records/json.rs`,
    `Bytes::from_owner`); the job and install pools take the same settings; answers written in one
    pass with the same bytes as the value tree (every zn-server test response checked);
    `Db::read_list` and `Db::groups`; a scanner kept on a statement error and dropped (counted,
    `LaneStat::cut_drops`) on a cut or a stop on this side; the prepared cache keyed by a 64-bit hash
    under its own random keys, an O(1) segmented LRU (audit2 B2), selections in field order (audit2
    B1). Closes audit2 A1 (dynamic part), B1, B2 and audit 2.1. Tests: zn-sql `tests/stream.rs` (at
    the byte limit and one byte under it, a reader answering behind a cut read, a cut scanner gone
    from `pg_stat_activity` (polled up to 30 s), deferred values charged to memory, `ZN-S335` with
    nothing sent and a tenant at most half, control characters counted as JSON, groups cut before a
    cursor that would not fit, a decode error, a
    statement timeout and a caller gone mid-stream giving back memory and scanner), zn-server
    `tests/answers.rs` (100 records of 1 MiB walked by `next` on search and on a read of their ids,
    deferred values on search, GET, a write's answer and show more, pages of control characters
    within the budget as JSON with memory covering the body, 100 integer fields of long names and
    a page of long decimals walked with every body within the budget (twenty fields renamed to
    63-byte names), side tables of many small related values with refs, `more` and `deferred` and
    pages of 3,000 small groups within the budget, money values of `1e-16000`, groups and tied NULL sort keys cut by
    bytes walked to the end, a fitted record's list walked through `related`, memory held until the
    body is freed, `503` with `Retry-After`) and `tests/memory.rs` (17 concurrent maximal answers
    within the tenant's half, resident memory sampled). Release note (client contract): a page may
    end before `limit` with `next` when its rows pass `ZN_ANSWER_BYTES`; a value over it reads
    `null` and is listed in `"deferred": {"<field>": {"<id>": <bytes>}}`; `503 ZN-H452` also means
    the answer memory stayed full.
    **Next, high priority (right after C5b):** deferred values get a field read route (substring chunks
    over keyset or a server cursor in zn-sql), a route budget and rule 19 tests; then the `deferred`
    side table gains an `href`. A byte-cut range read keeps its scanner (a portal with a row limit or
    a query cancel instead of a dropped connection, decisions 3 "Cut short"; today each cut costs a
    reconnect, about 5 ms on the dev Postgres, 10 to 20 ms with TLS and SCRAM). Also: raise the
    `ZN_ANSWER_CELLS` ceiling once the decoded size per value is measured; answer bytes, memory and
    cut drops per endpoint and tenant as metrics with the observability work (`Db::answers` and
    `Db::lanes` expose the counts now); charge the `refs` and `more` side tables; a byte budget for a
    wave's `Read` items.
    Observability PR 1 (`obs`, branch `feat/obs`; audit2 K, audit 6.1/6.2, owner answers 21-28,
    decisions 8 "Observability"): merged (private #63, f5bf81e): the `zn-obs` crate (ids, context, database hook,
    registry, Prometheus text, sources, log queue, process figures, benches); zn-server `observe.rs`
    (a scope per request, HTTP metrics, `zn-request-id`, `"request"` in error answers) and
    `metrics.rs` (the operator listener) built, live tests in `crates/zn-server/tests/observe.rs`;
    gates added (the check_repo stats rule, `tools/bench.py` with its baselines and the CI `perf` job,
    the deny bans); docs (decisions 8 "Observability as built", 10, 12 Monitoring). Merged (#63); the
    perf job runs `tools/bench.py check` against committed baselines. Review fixes (2026-12-13): slow
    statement logs carry no bind parameters (`log_parameter_max_length=0`); `Db::waves` exported
    (`zn_db_waves_total{pool,outcome}`); the stats rule reads any `pub fn x(&self) -> XStats` and wants
    the call and the `Stats` type in code, not comments; the scrape token is checked before the rate,
    refused scrapes have their own budget, the window is a `Limits` field; text logs redact like JSON;
    the answer codes are read from `docs/error-codes.md` at startup; route ids by one hash lookup; the
    request line, the scrape and the log queue made cheaper (the queue's deques are reused, so its heap
    blocks are deterministic); a `zn-server/layer` bench (observation around a stub router).
    Audit2 K is done for every source the server holds; known gap: `EgressShares` (no `Egress` in the
    server yet, decisions 8 "Observability as built"). Audit 6.1 (request metrics, statement counts per
    route) and 6.2 (the deterministic perf gate) done; latency ceilings, spans, logic, egress and job
    metrics are PR 2. The perf baselines hold the post-fix numbers (decisions 8 "Observability as
    built", budget against measured). Next: re-review, then merge.
    `feat/waves` (W2 C4a, 2026-12-11; decisions 8 "Waves", 5 `sql-0002-guard`): zn-sql `Wave`,
    `Db::write|open`, `Tx::send|finish` (one round trip per wave, the commit rule, `Outcome::Unknown`
    on a lost `COMMIT`), `Guard`/`Lock` verdicts in SQL through `zn_guard` (`ZNV01`-`ZNV06`,
    `ZN-S316`, `S317`, `S330`, `S334`; S331 and S336 released unused: S329 and S328 cover them),
    `DbConfig::lock_cap` and the server's `ZN_LOCK_CAP`, the `sql-0002-guard` migration in the server
    and CLI lists, and the `ref_many` delta form (item 11). Nothing in the server writes through waves
    yet (C4d); route budgets unchanged, plus a delta case. Review of #55: whole-set link writes never read the
    links (`zn_sql::query::KeepLinks`), one readable check per target model, the join sends nothing
    behind a request the client could not queue, `MAX_LOCK_CAP`. Next: C4b (array writes, version verdicts, id blocks), C4c,
    C4d; when C4d wires `Tx::recompute` into a route, its budget goes into `roundtrips.rs`.
    `feat/idempotency` (2026-12-12, merged as #59 in the earlier private repository, follow-ups #64; design in the private notes with the owner's answers A1, B1, C1; decisions 3 "Request
    keys" and "Unique conflicts per row"): zn-sql `request_key` (`zn_request_key`,
    `sql-0003-request-keys`: claim, finish guarded by `zn_guard`, look-up, sweep), `collisions`
    (unique conflicts per row in one statement), `ColumnType::Bytea`, `Check::Octets` and
    `Item::Fixed`; zn-auth `token::sha256_parts`, `random_bytes`; zn-server `records/key.rs`
    (`Idempotency-Key` on the four write routes, `ZN-H470`-`H473`, the `ZN_IDEMPOTENCY_*`
    settings, `ZN_IDEMPOTENCY_CLAIM_WAIT_MS` in the opening, `KeyMeter` per route), the key
    sweep in `zn.sweep` (one batch per job, a follow-up while full), `conflicts` on `ZN-H416`.
    Review of #59: refused-before-claim replays tested (a link turned unreadable, another body, an
    action whose `when` no longer holds), a deterministic `ZN-H472`, creates store the children's
    field names instead of their ids (no `ZN-H473` on creates), principal cache told on replays. Tests: zn-sql
    `tests/request_key.rs`, zn-server `tests/idempotency.rs` and the keyed budgets in
    `roundtrips.rs`. Follow-up tests (`test/idempotency-followups`): a replayed create with children
    equals the fresh answer (also at 1,000 children, the most a write sets; a create's answer never continues in `more`, since the one-record page is at least that), a replayed update and
    action drop the cached principal again (`tests/principal.rs`), and `KeyMeter::snapshot` per
    route after a claim, replay, mismatch and in-flight refusal. Exported per route since review
    2026-12-19 (`zn_idempotency_requests_total`, `zn_idempotency_claim_seconds_total`; #103). Next, kept queued (owner C, 2026-12-11): per-row unique conflicts for
    multi-row UPDATE (an action's write set of updates), the same statement with a self join for
    unchanged key columns. Applying an `ai: confirm` proposal sends `proposal:<id>` as its key and
    MCP tool calls `mcp:<call id>` when those channels land. Also next: a write rate limiter
    (rule 19: replays are rate limited; none exists on writes today).

Rules and tooling (2026-11-28): CLAUDE.md rule 21 and docs/decisions.md section 12, the system design
toolkit with a status per concept; the reviewer agent checks rules 17-21.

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
- CI runs on GitHub-hosted runners only. The repository has been public since 2026-12-14, so the minutes are
  free; the self-hosted VM runner `znova-vm` is retired and `ZN_RUNNER` is gone from `ci.yml`.
- The public repository starts at the same `main` as the private one, so commit hashes are unchanged. Pull
  requests #1 to #67 mentioned in this file live in the private archive `znova-private`; numbers start again
  at #1 here. Licence: PolyForm Strict 1.0.0 (source available, not open source; decisions 9).
- Personal `.claude/settings.local.json` turns off unrelated plugins and skills (SEO, video, marketing
  design, the minimal-code mode, other-domain skills), and enables typescript-lsp, rust-analyzer-lsp, security-guidance and
  context7 for this project only.
- TypeScript 7 has no tsserver: `~/.local/bin/typescript-language-server` is a shim to `tsc --lsp --stdio`.
- security-guidance reviews commits only (`ENABLE_STOP_REVIEW=0` in the local settings); each review
  counts against the usage limit.

## Waiting on the owner

Nothing is blocking: every 2026-12-15 question is answered, and migrations and version bumps no longer need the
owner (CLAUDE.md "Autopilot mode"). What is left:
- Scale proposals the owner has not decided yet: a per-database size ceiling and the custom-field filter limits
  (background item 9).
- Later: the machine-wide default Node stays 26.8.2 for now (owner, 2026-11-20); the owner deletes the old GitLab
  project themselves.
- CI-6: whether the encoded banned-terms list may stay public (it keeps the words out of searchable text, it does
  not hide them), move to a CI secret, or be hashed.
- MR-4 (action ops batched, rule 17): its builder spawn was declined by the autopilot several times; it waits for
  the owner to allow it.
- SDK-5 (the `ZN-M051` check as an AST allowlist), Next item 21: the owner allowed it on 2026-12-19; it is in
  review (pull request #119). SQL-13 was allowed by the owner on 2026-12-19 and is built.
Decided by the lead under autopilot rule 2 (2026-12-17), no longer waiting: SV-12(a) (decisions 8 "Per tenant
without tenant labels"); SDK-12, the base module gaps (company parent cycle check, case-insensitive login
uniqueness, one base unit per category, a user without companies reads themselves), Next item 20.

## Private research

Research reports and agent handoffs live in a separate private repository kept beside this clone, never part of
this one. It is committed and pushed whenever a report or handoff changes.

## Release checklist (later)

- Done 2026-12-14 with the move to a public repository: branch protection on `main` (the five CI checks
  required, no force push, linear history), the licence (PolyForm Strict 1.0.0), private vulnerability
  reporting, secret scanning with push protection, and approval before workflows run for outside contributors.
- Crates stay unpublished (`publish = false`); decide per crate when a release is planned.

## System reviews

Schedule and rules: CLAUDE.md, "Whole-system reviews". The lead adds one row per review and sets the next due
date. Reports are kept in the private notes; this table is the public log.

| Date | Kind | Areas | Result |
|---|---|---|---|
| 2026-12-14 | read-only code review (nothing built or run) | six areas: SQL and engine, server and auth, runtime and jobs, TypeScript SDK, CI, docs and security | about 55 findings ranked P1 to P3; the P1 items are in Next above |
| 2026-12-16 | measured (a scratch database of 50 tenants, one with 2 million rows, dropped after; runtime, jobs and server load; clippy and 1648 tests over the workspace; CI timings) | SQL and install at scale, runtime jobs and server, everything built and tested, re-check of the 2026-12-14 items (14 fixed, 3 in pull requests, the rest open) | 39 findings (34 measured, 5 new from the re-check); the P1 items are Next item 17 |
| 2026-12-17 | read-only code review (nothing built or run) | six areas: SQL and engine, runtime and jobs, server and auth, TypeScript SDK, CI and gates, docs and cross-crate security; re-check of the 2026-12-14 and 2026-12-16 items | about 70 findings ranked P1 to P3; seven P1 (Next 19), CI ones fixed in the review's CI pull request |
| 2026-12-18 | measured (scratch databases of 1,000,000 job and keyset rows and 100,000 tenants, dropped after; clippy and 1,914 tests over the workspace, all passing; CI timings over 30 runs; bundle sizes and test times) | six areas: SQL and engine, runtime and jobs, server and auth, TypeScript SDK, CI and gates, docs and cross-crate security; re-check of the 2026-12-17 items | closed: COMMIT counted once, stale status rows, the CI test step rebuild; P1 in Next item 21 (holds refreshed while serving, `Debug` of secrets, the `ZN-M051` scan, the row-comparison keyset, the tenant cache on suspend); about 20 P2 |
| 2026-12-18b | read-only code review (nothing built or run; `check_repo`, `guard` and the TypeScript tests read only) | six areas: SQL and engine, server and auth, runtime and jobs, TypeScript SDK, CI and gates, docs and cross-crate security; re-check of the 2026-12-18 items (holds, `Debug`, tenant cache, filter limits, trusted proxies done; readiness, the request-key meter, rule 20 metrics, SDK-5, SQL-13 open) | 51 findings, none ranked P1 by a reviewer; the lead ranked six P1 (Next item 22); the flaky headroom test that turned `main` red fixed in #76 |
| 2026-12-19 | measured (scratch databases of 100,000 tenants, 1,000,000 records and 100,000 companies, a fresh `zn migrate` with two tenants for isolation, a scratch HTTP server for the write window, all removed after; workspace clippy clean; the workspace tests are CI's full run on the same commit, green; CI timings over 30 runs) | six areas: SQL and engine, server and auth, runtime and jobs, TypeScript SDK, CI and gates, docs and cross-crate security; re-check of the 2026-12-18b items (reserved names, append-only keys, the isolation list, the `Debug` gate, job permissions, readiness, suspended admission, the data checker's links done; SDK-5, SQL-13, AUDIT-1, the status-row gate, rule 20 metrics open) | 43 findings; tenant isolation measured clean on every role; five P1, two ranked by the lead (Next item 23); the CI run of #90's merge was red on a GitHub network error and passed on a rerun |
| 2026-12-19b | read-only code review (nothing built or run; `check_repo` and `guard` self-tests run only) | six areas: SQL and engine, server and auth, runtime and jobs, TypeScript SDK, CI and gates, docs and cross-crate security; re-check of the 2026-12-19 items (holds, every company, concurrent DDL, unsynced count, control role, `zn serve` logging, the secret check, the request-key meter, the checkout retry done; SQL-13, rule 20 job metrics, AUDIT-1, the status-row gate open) | 46 findings, two ranked P1 by a reviewer; the lead ranked three P1 (Next item 25), two of them races in #106's write runs; the CI job timeouts below the checkout retry fixed in #112 |
| 2026-12-20 | measured (scratch databases of 1,000,000 records with 100,000 more tenants, a fresh `zn migrate` with two tenants for isolation and the role checks, two-session lock and race tests, all dropped after; workspace clippy and tests are CI's full runs on main, green on each merge; CI timings over 30 runs; `check_repo` 6.0 s; the TypeScript suite 321 tests in 396 s; bundle sizes) | six areas: SQL and engine, server and auth, runtime and jobs, TypeScript SDK, CI and gates, docs and cross-crate security; re-check of the 2026-12-19b items (the write-run races reproduced and fixed, the control role, the SDK record ids, the job metrics, the tool self-test gates done; the listener eviction, the effect key, the CPU deadline on compile, the duplicate indexes, AUDIT-1 open) | about 55 findings; tenant isolation measured clean; four P1 ranked by the lead (Next item 27), three of them in the start's role checks; one report finding rejected (a stale-dist guess that was a test expectation) |

Next review: due by 2027-01-03, or after 15 more merged pull requests (#129 onward), whichever comes first, before
new builders start. Kind: read-only code review (the kinds take turns; 2026-12-20 was measured); it also
re-checks the open items of the reviews before it.

## Routines

Rules: CLAUDE.md, "Routines". The lead updates the last done and next due columns.

| Routine | How often | Last done | Next due |
|---|---|---|---|
| RO1 Dependency and advisory scan (CI schedule, and every push to `main` since 2026-12-18) | daily | 2026-12-15 (started: `.github/workflows/scan.yml`, `cargo deny check` and `pnpm audit`; first scheduled run 2026-12-16 05:17 UTC) | daily; read a failed run the same day. GitHub disables a scheduled workflow after 60 days without repository activity: re-enable it if that happens |
| RO8 Action and crate update pass (7-day cooldown) | weekly | 2026-12-20 (pnpm 12.20.0 to 12.29.0, released 2026-12-10, both lockfiles' 17 hashes equal; actions/checkout v7.0.1, actions/cache v6.1.0 and actions/setup-node v7.2.0 current; crates: `cargo update --dry-run` now takes 44 semver-compatible updates past the cooldown, landing as their own pull request since the lock change rebuilds and lints the whole workspace) | by 2026-12-27 |
| RO2 Upgrade test gate, previous release to current, with data; a second run changes nothing | every pull request touching manifests, migrations, install | not yet (queued) | when the gate lands |
| RO3 VM housekeeping (disk, scratch databases, worktrees, branches) | weekly | 2026-12-19 (disk 63 % to 39 %, 119 GB free: build variants and incremental caches in `target/debug` untouched for over a day removed, 71 GB to 24 GB, a check build afterwards fine; six merged local branches deleted; no worktree left; no headless browser or profile directory; only the testkit's 36 template databases (294 MB), kept as rebuildable caches) | by 2026-12-26 |
| RO4 Autopilot usage report; owner questions open over 7 days and pull requests over 3 days | weekly | 2026-12-19 (11 windows since 2026-12-17, 14 limit events: soft-limit wind-downs and two hard stops, one when automatic work was switched off and one at 96 %; idle nudges at 72 to 81 % came while two Rust builders filled the slots and the lead waited on reviews and CI; no owner question open over 7 days, three answered ones closed; no pull request open over 3 days) | by 2026-12-26 |
| RO5 Security review by the strongest model | monthly, and before the first customer | not yet | by 2027-01-14, or before the first customer |
| RO6 Lessons become gates in `tools/guard.sh` or `tools/check_repo.py` | whenever a lesson repeats | 2026-12-15 (first instance: `check_private_paths` in `tools/check_repo.py`, no tracked file names a path in the private notes folder); 2026-12-16 (CI-5, pull request #27, branch `ci/rule7-rule11-gates`: `check_sql_text` in `tools/check_repo.py` for rule 7, no SQL text outside `zn-sql` and no Postgres client crate in another member; a secret scan in `tools/guard.sh` for rule 11; none found on `main`); 2026-12-17 (`.githooks/pre-push` with `tools/push_crates.py`: clippy over the changed members and their direct dependents before every push, after two red CI runs from pushing before clippy); 2026-12-18 (#79: the pre-commit hook and `check_repo.py --self-test` clear git's repository variables, `GIT_REPO_VARS`, after a self-test's temporary repositories committed over a branch and set `core.bare`; #84: the secrets-in-Debug gate covers key material, URLs and tuple structs); 2026-12-19 (CI checks each member's library alone, after #71's `tokio::join!` built only through feature unification; measured 152 s warm and 223 s cold on 2 cores, all 15 members pass); 2026-12-20 (`.githooks/pre-commit` rebuilds the dists when SDK or module sources are staged and fails on an unstaged dist change: a stale dist was pushed twice; the guard's rule 5 refuses a leftover temporary debug mark in a comment, after one reached a pushed commit) | next time a lesson repeats; start by listing the lessons a script could catch |
| RO7 Restore drill | quarterly, and before the first customer | not yet | before the first customer |
| GitHub vulnerability alerts | on | 2026-12-14 | n/a |
